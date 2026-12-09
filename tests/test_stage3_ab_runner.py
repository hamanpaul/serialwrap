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

import ast
import builtins
import contextlib
import contextvars
import dis
import errno
import functools
import hashlib
import io
import json
import linecache
import math
import os
import random
import re
import shutil
import stat
import sys
import time
import tokenize
import itertools
from dataclasses import replace
from types import SimpleNamespace
from pathlib import Path
from typing import Any

import pytest

import fakes_suites
import stage3_fakes as fakes
from tools.stage3 import ab_diff, ab_manifest, ab_verdict, release_check, suites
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
    """相同內容的 YAML 只解析一次（純測試加速，語意見 ``fakes_suites.yaml_parse_cache``）。"""
    with fakes_suites.yaml_parse_cache():
        yield


class _RunDirRecorder:
    """R10-07：只記錄本測試經由 ``dut_state`` 建立的 ``sw-ab-*`` RUN_DIR，測試結束後收拾。

    測試自己建立的目錄由受控清單回收：只刪清單內、仍是同一個（dev, inode）且非 symlink 的目錄。
    """

    def __init__(self, module):
        self._module = module
        self.created: list[tuple[str, int, int]] = []

    def __getattr__(self, name):
        return getattr(self._module, name)

    def mkdtemp(self, *args, **kwargs):
        created = self._module.mkdtemp(*args, **kwargs)
        metadata = os.lstat(created)
        self.created.append((created, metadata.st_dev, metadata.st_ino))
        return created

    def cleanup(self):
        import shutil

        for path, device, inode in self.created:
            try:
                metadata = os.lstat(path)
            except FileNotFoundError:
                continue
            if (stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode)
                    and (metadata.st_dev, metadata.st_ino) == (device, inode)):
                shutil.rmtree(path, ignore_errors=True)


@pytest.fixture(autouse=True)
def _reclaim_test_run_dirs(monkeypatch):
    import tempfile

    from tools.stage3 import dut_state

    recorder = _RunDirRecorder(tempfile)
    monkeypatch.setattr(dut_state, "tempfile", recorder)
    yield recorder
    recorder.cleanup()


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


def _nested_code(root_code, suffix):
    pending = [root_code]
    while pending:
        code = pending.pop()
        if code.co_qualname.endswith(suffix):
            return code
        pending.extend(value for value in code.co_consts if isinstance(value, type(root_code)))
    raise AssertionError(f"找不到位元組碼函式：{suffix}")


def _monitor_instructions(function, callback, code_objects):
    """以 sys.monitoring 的 INSTRUCTION 事件執行一次函式，結束時釋放工具 ID。"""
    monitoring = sys.monitoring
    tool_id = next((candidate for candidate in range(6) if monitoring.get_tool(candidate) is None), None)
    if tool_id is None:
        pytest.skip("需要 sys.monitoring（Python 3.12+）且有可用的監測工具 ID")
    monitoring.use_tool_id(tool_id, "stage3-ab-r13")
    event = monitoring.events.INSTRUCTION
    monitoring.register_callback(tool_id, event, callback)
    monitoring.set_events(tool_id, 0)
    for code in code_objects:
        monitoring.set_local_events(tool_id, code, event)
    try:
        return function()
    finally:
        for code in code_objects:
            monitoring.set_local_events(tool_id, code, 0)
        monitoring.register_callback(tool_id, event, None)
        monitoring.free_tool_id(tool_id)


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


_ORACLE_RANK = {name: index for index, name in enumerate(
    ("FAIL", "BASELINE_INVALID", "INFRA_ERROR", "ABORTED", "PASS")
)}


def _oracle_order(event):
    """發生順序：一般事件 (seq, 0)；共同出口補記的事件帶 order（原始中斷清單的位置）。"""
    return event.get("order") or (event["seq"], 0)


def expected_decision(spec_events, planned_orders=()):
    """測試側獨立參考判定；只讀宣告事件，不引用產品 reducer 或 verdict 表。"""
    candidates = [event for event in spec_events if event["verdict"] is not None]
    if not candidates:
        raise ValueError("預期事件必須包含顯式判定候選")
    winner = min(candidates, key=lambda event: (_ORACLE_RANK[event["verdict"]], _oracle_order(event)))
    stop = any(event["stop"] in {"block_sides", "stop_run"} for event in spec_events)
    if winner["verdict"] == "PASS" and planned_orders:
        completed = {
            event["round"] for event in spec_events
            if event.get("point") == "round.combine"
            and event["use"] == "round_combine"
            and event["verdict"] == "PASS"
        }
        if not set(range(1, len(planned_orders) + 1)) <= completed:
            raise ValueError("planned round lacks a completed PASS comparison")
    if winner["verdict"] != "FAIL":
        return (winner["verdict"], winner["reason_code"], winner["seq"], winner["seq"], stop)

    winning_round = winner["round"]
    same_round = [event for event in spec_events if event["round"] == winning_round]
    aborts = [event for event in same_round if event["use"] == "round_abort"]
    if aborts:
        reason = min(aborts, key=_oracle_order)
        return ("FAIL", reason["reason_code"], winner["seq"], reason["seq"], stop)
    comparators = [event for event in same_round if event["use"] == "round_comparator"]
    if comparators:
        reason = min(comparators, key=_oracle_order)
        return ("FAIL", "HARNESS_COMPARATOR_ERROR", winner["seq"], reason["seq"], stop)
    combines = [event for event in same_round
                if event["use"] == "round_combine" and event["verdict"] == "FAIL"]
    if combines:
        reason = min(combines, key=_oracle_order)
        return ("FAIL", reason["reason_code"], winner["seq"], reason["seq"], stop)
    return ("FAIL", None, winner["seq"], winner["seq"], stop)


def _oracle_event(seq, verdict, reason_code=None, *, round=None, use="run_only", stop="none",
                  point=None, side=None, kind="value", attempt=1, cause_seq=None,
                  exception_type=None, order=None):
    event = {"seq": seq, "kind": kind, "point": point, "round": round, "side": side,
             "attempt": attempt, "verdict": verdict, "reason_code": reason_code,
             "stop": stop, "cause_seq": cause_seq, "use": use,
             "exception_type": exception_type}
    if order is not None:
        event["order"] = order
    return event


def _product_reducer_input(spec_events):
    """把手寫 oracle 事件轉成 reducer 公開接受的事件列；不參與 oracle 推導。"""
    return [{
        "seq": event["seq"], "kind": event["kind"], "point": event["point"],
        "round": event["round"], "side": event["side"], "attempt": event["attempt"],
        "verdict": event["verdict"], "reason_code": event["reason_code"],
        "stop": event["stop"], "cause_seq": event["cause_seq"],
        "_reason_use": event["use"],
        **({"_order": event["order"]} if event.get("order") else {}),
    } for event in spec_events]


def _assert_product_matches_oracle(spec_events, planned_orders=()):
    expected = expected_decision(spec_events, planned_orders)
    # 這裡只把產品 reducer 當受測對象；上方 oracle 完全獨立手寫。
    reducer = getattr(ab_runner, "_reduce_events")
    actual = reducer(_product_reducer_input(spec_events), planned_orders=planned_orders or None)
    assert (actual.verdict, actual.reason_code, actual.winner_seq, actual.reason_seq) == expected[:4]
    return expected


def _assert_candidate_events(report, expected):
    """逐筆比對宣告候選，不接受缺漏、額外事件或順序偏移。"""
    actual = [
        (event["point"], event["round"], event["side"], event["verdict"], event["reason_code"], event["stop"])
        for event in report["events"] if event["verdict"] is not None
    ]
    assert actual == expected, f"宣告候選與事件紀錄不一致：expected={expected!r}, actual={actual!r}"


def _cause_event(point, kind="observation"):
    """預期側的因果指標：指向某個非候選公開事件（以接點與 kind 表示），例如成功觀測。"""
    return ("event", point, kind)


def _normalized_cause(event, *, by_seq, position, candidate_rank):
    """R11-03：以完整公開 events 正規化 cause_seq，明確區分四種情況。

    - None：沒有因果連結；
    - 整數：指向第 N 個候選（與預期序列的候選位置對齊）；
    - ("event", point, kind)：指向某個非候選事件（observation 等）；
    - ("missing", seq)：指向不存在的 seq；("not-earlier", seq)：指向自己或之後的事件（因果順序錯誤）。
    """
    cause = event.get("cause_seq")
    if cause is None:
        return None
    if cause not in by_seq:
        return ("missing", cause)
    if position[cause] >= position[event["seq"]]:
        return ("not-earlier", cause)
    if cause in candidate_rank:
        return candidate_rank[cause]
    target = by_seq[cause]
    return ("event", target["point"], target["kind"])


def _assert_public_events_match_oracle(report, expected_events, planned_orders=()):
    """只用手寫 oracle 事件檢查完整候選序列（含因果指標）與公開 decision 投影。"""
    all_events = report["events"]
    by_seq = {event["seq"]: event for event in all_events}
    assert len(by_seq) == len(all_events), "公開事件 seq 重複"
    position = {event["seq"]: index for index, event in enumerate(all_events, start=1)}
    actual = [event for event in all_events if event["verdict"] is not None]
    actual_rank = {event["seq"]: index for index, event in enumerate(actual, start=1)}
    # 非候選事件若帶因果指標，也必須指向既有且更早的事件。
    for event in all_events:
        if event["verdict"] is None and event.get("cause_seq") is not None:
            normalized = _normalized_cause(event, by_seq=by_seq, position=position, candidate_rank=actual_rank)
            assert not (isinstance(normalized, tuple) and normalized[0] in {"missing", "not-earlier"}), event
    expected_rows = []
    for index, event in enumerate(expected_events, start=1):
        expected_rows.append({**event, "seq": index})
    actual_rows = []
    for event in actual:
        actual_rows.append({
            "point": event["point"], "round": event["round"], "side": event["side"],
            "kind": event["kind"], "verdict": event["verdict"],
            "reason_code": event["reason_code"], "stop": event["stop"],
            "attempt": event["attempt"],
            "cause_seq": _normalized_cause(event, by_seq=by_seq, position=position, candidate_rank=actual_rank),
            "exception_type": event["exception_type"],
        })
    expected_public = [{
        "point": event["point"], "round": event["round"], "side": event["side"],
        "kind": event["kind"], "verdict": event["verdict"],
        "reason_code": event["reason_code"], "stop": event["stop"],
        "attempt": event["attempt"], "cause_seq": event["cause_seq"],
        "exception_type": event.get("exception_type"),
    } for event in expected_rows]
    assert actual_rows == expected_public, (
        f"產品候選序列不符手寫接點規則：expected={expected_public!r}, actual={actual_rows!r}"
    )

    expected = expected_decision(expected_events, planned_orders)
    decision = report["decision"]
    actual_winner = actual_rank.get(decision["winner_seq"])
    actual_reason = actual_rank.get(decision["reason_seq"])
    assert (report["verdict"], report["reason_code"], actual_winner, actual_reason) == expected[:4]
    assert (decision["verdict"], decision["reason_code"], actual_winner, actual_reason) == expected[:4]
    return expected


def _assert_run_journal_matches_oracle(journal, expected_events, planned_orders=()):
    """無報告出口以執行時 journal 驗事件；由產品 reducer 重放後再與獨立 oracle 比較。"""
    product = ab_runner._reduce_events(journal, planned_orders=planned_orders or None)
    report = {
        "events": [
            {key: event[key] for key in (
                "seq", "kind", "point", "round", "side", "attempt", "verdict",
                "reason_code", "stop", "cause_seq", "exception_type", "exit_code",
            ) if key in event}
            for event in journal
        ],
        "verdict": product.verdict,
        "reason_code": product.reason_code,
        "decision": {
            "verdict": product.verdict,
            "reason_code": product.reason_code,
            "winner_seq": product.winner_seq,
            "reason_seq": product.reason_seq,
        },
    }
    return _assert_public_events_match_oracle(report, expected_events, planned_orders)


def _assert_a_release_status_and_event_order(report):
    a_side = next(side for side in report["sides"] if side["label"] == "A")
    assert a_side["release"]["released"] is False
    assert any(check["name"] == "leaked_daemon" and check["status"] == "held"
               for check in a_side["release"]["checks"])
    assert not any(side["label"] == "B" for side in report["sides"])

    suite = [event for event in report["events"] if event["side"] == "A"
             and event["point"] == "side.suite_status" and event["verdict"] == "INFRA_ERROR"
             and event["reason_code"] == "HARNESS_SUITE_INFRA_ERROR"]
    release = [event for event in report["events"] if event["side"] == "A"
               and event["point"] == "side.release_result" and event["verdict"] == "INFRA_ERROR"
               and event["reason_code"] == "HARNESS_RELEASE_UNCONFIRMED"]
    assert len(suite) == len(release) == 1
    assert suite[0]["stop"] == release[0]["stop"] == "block_sides"
    assert suite[0]["seq"] < release[0]["seq"]
    assert not any(event["side"] == "B" for event in report["events"])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1,
                      side="A", point="side.suite_status", kind="value", use="round_abort",
                      stop="block_sides"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1,
                      side="A", point="side.release_result", kind="value", use="round_abort",
                      stop="block_sides"),
    ], planned_orders=(("A", "B"),))


def test_expected_decision_has_hand_written_golden_vectors():
    cases = [
        ([_oracle_event(1, "PASS")], ("PASS", None, 1, 1, False)),
        ([_oracle_event(1, "ABORTED", "HARNESS_ABORTED", stop="stop_run")],
         ("ABORTED", "HARNESS_ABORTED", 1, 1, True)),
        ([_oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED"),
          _oracle_event(2, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")],
         ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", 1, 1, False)),
        ([_oracle_event(1, "INFRA_ERROR", None),
          _oracle_event(2, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")],
         ("INFRA_ERROR", None, 1, 1, False)),
        ([_oracle_event(1, "FAIL", None, round=1, use="finding"),
          _oracle_event(2, "INFRA_ERROR", "HARNESS_ABORTED", round=1, use="round_abort")],
         ("FAIL", "HARNESS_ABORTED", 1, 2, False)),
        ([_oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1,
                        use="round_comparator"),
          _oracle_event(2, "FAIL", None, round=1, use="finding")],
         ("FAIL", "HARNESS_COMPARATOR_ERROR", 2, 1, False)),
        ([_oracle_event(1, "BASELINE_INVALID", "HARNESS_BASELINE_INVALID", round=1,
                        use="round_combine"),
          _oracle_event(2, "FAIL", None, round=2, use="round_combine")],
         ("FAIL", None, 2, 2, False)),
    ]
    for events, expected in cases:
        assert expected_decision(events) == expected
        assert _assert_product_matches_oracle(events) == expected


def test_expected_decision_is_order_and_grouping_independent_for_finite_event_set():
    """固定金標集合窮舉每個子集、所有輸入排列、分組切點與重複合併；不做隨機抽樣。

    每組事件同時交給獨立 oracle 與產品 _reduce_events，兩輪 PASS 完成事實固定在每次輸入。
    """
    planned = (("A", "B"), ("B", "A"))
    required_pass_facts = (
        _oracle_event(1, "PASS", None, round=1, use="round_combine",
                      point="round.combine", kind="decision"),
        _oracle_event(2, "PASS", None, round=2, use="round_combine",
                      point="round.combine", kind="decision"),
    )
    optional = (
        _oracle_event(3, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, use="run_only"),
        _oracle_event(4, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1,
                      use="round_abort", stop="block_sides"),
        _oracle_event(5, "FAIL", None, round=1, use="finding"),
        _oracle_event(6, "BASELINE_INVALID", "HARNESS_BASELINE_INVALID", round=2,
                      use="round_combine", point="round.combine", kind="decision"),
    )
    def join(left, right):
        merged = {}
        for event in (*left, *right):
            previous = merged.get(event["seq"])
            assert previous is None or previous == event
            merged[event["seq"]] = event
        return list(merged.values())

    with pytest.raises(ValueError, match="必須包含顯式判定候選"):
        expected_decision(())

    for length in range(0, len(optional) + 1):
        for selected in itertools.combinations(optional, length):
            events = (*required_pass_facts, *selected)
            expected = expected_decision(events, planned)
            for traversal in itertools.permutations(events):
                assert expected_decision(traversal, planned) == expected
                _assert_product_matches_oracle(traversal, planned)
                for cuts in itertools.product((False, True), repeat=len(traversal) - 1):
                    groups, current = [], []
                    for index, event in enumerate(traversal):
                        current.append(event)
                        if index == len(traversal) - 1 or cuts[index]:
                            groups.append(current)
                            current = []
                    combined = []
                    for group in groups:
                        combined = join(combined, group)
                    assert expected_decision(combined, planned) == expected
                    duplicated = join(combined, combined)
                    assert expected_decision(duplicated, planned) == expected
                    _assert_product_matches_oracle(combined, planned)
                    _assert_product_matches_oracle(duplicated, planned)


def _join_events(left, right):
    merged = {}
    for event in (*left, *right):
        previous = merged.get(event["seq"])
        assert previous is None or previous == event
        merged[event["seq"]] = event
    return list(merged.values())


def test_expected_decision_and_product_reducer_agree_on_every_subset_order_and_grouping():
    """R10-09：補回 43b943ab 的窮舉面「任意非空子集 × 全排列 × 分組 × 重複」，不限含 PASS 完成事實。

    字母表包含 43b943ab 原本的 4 個事件（run_only 的 COMPARATOR、round_abort 的 RELEASE、FAIL finding、
    第 2 輪 PASS combine），另加第 2 輪 round_abort 的 ABORTED，覆蓋面是原本的超集：
    原本 15 個子集／64 種排列／316 種分組；本測試 31 個子集／325 種排列／3165 種分組，每組都同時以
    獨立 oracle 與產品 _reduce_events 比對（原本只驗 oracle 自身）。上一支測試保留新的完成性檢查。
    """
    alphabet = (
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, use="run_only"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1,
                      use="round_abort", stop="block_sides"),
        _oracle_event(3, "FAIL", None, round=1, use="finding"),
        _oracle_event(4, "PASS", None, round=2, use="round_combine", point="round.combine", kind="decision"),
        _oracle_event(5, "ABORTED", "HARNESS_ABORTED", round=2, use="round_abort", stop="stop_run"),
    )
    counted = {"subsets": 0, "traversals": 0, "groupings": 0}
    for length in range(1, len(alphabet) + 1):
        for selected in itertools.combinations(alphabet, length):
            counted["subsets"] += 1
            expected = expected_decision(selected)
            for traversal in itertools.permutations(selected):
                counted["traversals"] += 1
                assert expected_decision(traversal) == expected
                assert _assert_product_matches_oracle(traversal) == expected
                for cuts in itertools.product((False, True), repeat=len(traversal) - 1):
                    counted["groupings"] += 1
                    groups, current = [], []
                    for index, event in enumerate(traversal):
                        current.append(event)
                        if index == len(traversal) - 1 or cuts[index]:
                            groups.append(current)
                            current = []
                    combined = []
                    for group in groups:
                        combined = _join_events(combined, group)
                    duplicated = _join_events(combined, combined)
                    assert expected_decision(combined) == expected
                    assert expected_decision(duplicated) == expected
                    assert _assert_product_matches_oracle(combined) == expected
                    assert _assert_product_matches_oracle(duplicated) == expected
    assert counted == {"subsets": 31, "traversals": 325, "groupings": 3165}


def test_expected_decision_and_product_reducer_require_all_planned_pass_rounds():
    planned = (("A", "B"), ("B", "A"))
    incomplete = [_oracle_event(1, "PASS", round=1, use="round_combine",
                                point="round.combine", kind="decision")]
    with pytest.raises(ValueError, match="planned round lacks a completed PASS comparison"):
        expected_decision(incomplete, planned)
    with pytest.raises(ValueError, match="planned round lacks a completed PASS comparison"):
        getattr(ab_runner, "_reduce_events")(_product_reducer_input(incomplete), planned_orders=planned)
    complete = [*incomplete, _oracle_event(2, "PASS", round=2, use="round_combine",
                                           point="round.combine", kind="decision")]
    assert _assert_product_matches_oracle(complete, planned)[:2] == ("PASS", None)


def test_ab_env_template_clones_isolate_files_and_mutable_fake_state(tmp_path):
    template = _env(tmp_path / "template")
    first = template.isolated(tmp_path / "cell-one")
    second = template.isolated(tmp_path / "cell-two")

    assert first.repo != second.repo
    assert first.runner is not second.runner
    assert first.functest is not second.functest
    assert first.m.source_sha256 == second.m.source_sha256
    first.runner.calls.append({"kind": "fixture-only"})
    first.functest.sources[("B", 1)] = [{"side": "b", "case": "one", "source_ref": "x", "reason": "x"}]
    first.functest._counter = 99
    assert second.runner.calls == []
    assert second.functest.sources == {}
    assert second.functest._counter == 0
    assert template.runner.calls == []
    assert template.functest.sources == {}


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
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    sides = [call["side"] for call in _functest(env)]
    assert sides and set(sides) == {"A"}
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    _assert_a_release_status_and_event_order(report)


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
    assert res.reason_code == "HARNESS_SUITE_INFRA_ERROR"
    if release_unknown:
        assert next(side for side in res.sides if side.label == "B").abort_code == "HARNESS_SUITE_INFRA_ERROR"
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
    # 2026-12-03 第 10 輪待決事項裁決第 1 項：比較器 notes 記「接點加 HarnessError(<code>)」，不寫 detail。
    assert "comparator failed: round.diff_l15: HarnessError(HARNESS_COMPARATOR_ERROR)" in second.notes
    assert "synthetic comparator failure" not in Path(res.report_path).read_text(encoding="utf-8")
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
        # 2026-12-03 第 10 輪待決事項裁決第 1 項：接點加 HarnessError(<code>)，報告不含 detail 原文。
        assert "comparator failed: round.diff_l15: HarnessError(HARNESS_COMPARATOR_ERROR)" in first.notes
        assert "synthetic comparator failure" not in Path(res.report_path).read_text(encoding="utf-8")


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


@pytest.mark.parametrize(
    ("phase_name", "root_report_exists", "run_files_exist"),
    [
        ("before_command_effect", False, False),
        ("after_run_files_before_root_report", False, True),
        ("after_root_report_before_return", True, True),
    ],
    ids=["before-command-effect", "files-before-root-report", "root-report-before-return"],
)
def test_functest_phase_hook_preserves_real_filesystem_timing(
    tmp_path, phase_name, root_report_exists, run_files_exist,
):
    env = _env(tmp_path)
    injected = KeyboardInterrupt("fixture phase interruption")
    calls = []

    def interrupt(phase, argv, call_env, side, round_, run_index):
        calls.append((phase, side, round_, run_index, tuple(argv), call_env.get("SW_STAGE3_SIDE")))
        if side == "A" and round_ == 1:
            raise injected

    setattr(env.functest, phase_name, interrupt)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is injected
    assert calls and calls[0][0] == phase_name
    report_dir = tmp_path / "out" / "r1-A" / "report"
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "ABORTED"
    case_id = env.m.case_ids[0]
    run_dir = report_dir / case_id / "bridge" / "0"
    assert run_dir.is_dir() is run_files_exist
    assert (run_dir / "manifest.json").is_file() is run_files_exist
    saved_case_report = report_dir / case_id / "func-test-report.json"
    assert saved_case_report.is_file() is root_report_exists
    assert (report_dir / "endpoints.json").is_file()


def test_suite_interruption_collects_real_product_files_as_unverified(tmp_path):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    injected = KeyboardInterrupt("after B root report, before SuiteRun return")

    def interrupt_after_b_report(phase, _argv, _call_env, side, round_, _run_index):
        if phase == "after_root_report_before_return" and side == "B" and round_ == 1:
            raise injected

    env.functest.after_root_report_before_return = interrupt_after_b_report
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is injected
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    b_side = next(side for side in report["sides"] if side["label"] == "B")
    assert b_side["suite"] is None
    assert b_side["identity_verified"] is False
    assert report["product_failures"] == []
    unverified = [row for row in report["unverified_failures"]
                  if row.get("side") == "b" and row.get("round") == 1]
    assert len(unverified) == len(env.failure_sources("B", 1))
    assert unverified
    assert any(event["point"] == "side.collect_findings" and event["side"] == "B"
               and event["round"] == 1 and event["verdict"] is None
               for event in report["events"])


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


def _posix_os_proxy():
    class Proxy:
        name = "posix"

        def __getattr__(self, name):
            if name == "geteuid":
                return lambda: 1000
            return getattr(os, name)

    return Proxy()


def _patch_out_dir_stat(monkeypatch, output: Path, *, mode: int):
    original = Path.lstat

    def lstat(path):
        result = original(path)
        if Path(path) == output:
            return SimpleNamespace(
                st_mode=stat.S_IFDIR | mode,
                st_uid=1000,
                st_dev=result.st_dev,
                st_ino=result.st_ino,
            )
        return result

    monkeypatch.setattr(Path, "lstat", lstat)


def test_out_dir_mkdir_failure_has_no_report(tmp_path, monkeypatch):
    env = _env(tmp_path)
    output = tmp_path / "out"
    original = Path.mkdir

    def fail_target(path, *args, **kwargs):
        if Path(path) == output:
            raise OSError("mkdir denied")
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, "mkdir", fail_target)
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value.code == "HARNESS_MANIFEST_INVALID"
    assert excinfo.value.detail == "out_dir not secured: OSError"
    assert not output.exists()
    assert not env.recorded()


@pytest.mark.parametrize("mode", [0o755, 0o600], ids=["group-accessible", "owner-mode-not-0700"])
def test_out_dir_unsecured_after_mkdir_has_fixed_rejection_detail(tmp_path, monkeypatch, mode):
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, output, mode=mode)

    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value.code == "HARNESS_MANIFEST_INVALID"
    assert excinfo.value.detail.startswith("out_dir not secured:")
    assert not (output / "ab-report.json").exists()
    assert not env.recorded()
    assert not output.exists() or list(output.iterdir()) == []


def test_out_dir_chmod_failure_with_verified_security_enters_reported_infra(tmp_path, monkeypatch):
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, output, mode=0o700)
    original = Path.chmod

    def fail_target(path, mode, *args, **kwargs):
        if Path(path) == output:
            raise OSError("chmod failed after secure creation")
        return original(path, mode, *args, **kwargs)

    monkeypatch.setattr(Path, "chmod", fail_target)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert report["verdict"] == "INFRA_ERROR"
    assert not _functest(env)
    assert any(event["point"] == "out_dir.chmod" and event["verdict"] == "INFRA_ERROR"
               for event in report["events"])


def test_out_dir_chmod_general_failure_with_verified_security_matches_oracle(tmp_path, monkeypatch):
    """§3.7／R10-06：out_dir 前置的一般例外（chmod 失敗但安全可證明）也做完整序列比對與報告文字檢查。"""
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, output, mode=0o700)
    original = Path.chmod

    def fail_target(path, mode, *args, **kwargs):
        if Path(path) == output:
            raise PermissionError(13, _SECRET_MESSAGE, _SECRET_PATH)
        return original(path, mode, *args, **kwargs)

    monkeypatch.setattr(Path, "chmod", fail_target)
    result = _run(tmp_path, env)
    report_text = Path(result.report_path).read_text(encoding="utf-8")
    _assert_report_has_no_exception_text(report_text)
    _assert_public_events_match_oracle(json.loads(report_text), [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", point="out_dir.chmod", kind="exception",
                      stop="block_sides", use="run_only", exception_type="PermissionError"),
    ])
    assert not _functest(env)


@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit"])
def test_out_dir_chmod_non_general_with_verified_security_reports_then_reraises(
    tmp_path, monkeypatch, exception_kind,
):
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, output, mode=0o700)
    injected = (KeyboardInterrupt(str(output)) if exception_kind == "keyboard-interrupt"
                else SystemExit(str(output)))

    def fail_chmod(path, *_args, **_kwargs):
        if Path(path) == output:
            raise injected

    monkeypatch.setattr(Path, "chmod", fail_chmod)
    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is injected
    assert not env.recorded()
    report_path = output / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    verdict, reason, stop, exception_type = (
        ("ABORTED", "HARNESS_ABORTED", "stop_run", "KeyboardInterrupt")
        if exception_kind == "keyboard-interrupt"
        else ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run", "SystemExit")
    )
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, verdict, reason, point="out_dir.chmod", kind="exception",
                      stop=stop, use="run_only", exception_type=exception_type),
    ])


def test_out_dir_security_metadata_failure_has_no_report(tmp_path, monkeypatch):
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    original = Path.lstat
    count = 0

    def fail_security_check(path):
        nonlocal count
        if Path(path) == output:
            count += 1
            if count >= 2:
                raise OSError("metadata unavailable")
        return original(path)

    monkeypatch.setattr(Path, "lstat", fail_security_check)
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value.code == "HARNESS_MANIFEST_INVALID"
    assert excinfo.value.detail.startswith("out_dir not secured:")
    assert not (output / "ab-report.json").exists()
    assert not env.recorded()


@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit"])
def test_out_dir_unsafe_after_chmod_non_general_reraises_original(tmp_path, monkeypatch, exception_kind):
    env = _env(tmp_path)
    output = tmp_path / "out"
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, output, mode=0o755)
    injected = KeyboardInterrupt(str(output)) if exception_kind == "keyboard-interrupt" else SystemExit(str(output))

    def fail_chmod(path, *_args, **_kwargs):
        if Path(path) == output:
            raise injected
        return None

    monkeypatch.setattr(Path, "chmod", fail_chmod)
    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is injected
    assert not (output / "ab-report.json").exists()
    assert not env.recorded()
    assert not output.exists() or list(output.iterdir()) == []


@pytest.mark.parametrize("target", ["snapshot_from_endpoints", "verify_released"])
def test_release_harness_error_synthesizes_unreleased(tmp_path, monkeypatch, target):
    """第 7 項：釋放檢查拋 HarnessError → 合成 released=False，abort 為 RELEASE_UNCONFIRMED。

    release.error 依 2026-12-03 第 10 輪待決事項裁決第 1 項記「接點加 HarnessError(<code>)」，不記 detail。
    """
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
    point = "side.snapshot" if target == "snapshot_from_endpoints" else "side.verify_released"
    assert report["sides"][0]["release"]["error"] == f"{point} failed: HarnessError(HARNESS_RELEASE_UNCONFIRMED)"
    assert "synthetic release failure" not in Path(res.report_path).read_text(encoding="utf-8")
    assert report["sides"][0]["cleanup_violations"] == []
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point=point, kind="exception", stop="block_sides", use="round_abort",
                      exception_type="HarnessError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=1),
    ], (("A", "B"),))


def test_snapshot_failure_never_calls_verifier_and_records_synthetic_release(tmp_path, monkeypatch):
    env = _env(tmp_path)
    verifier_calls = []
    original_verify = release_check.verify_released

    def snapshot_error(*_args, **_kwargs):
        raise HarnessError("HARNESS_RELEASE_UNCONFIRMED", "snapshot unavailable")

    def track_verify(*args, **kwargs):
        verifier_calls.append(args[0])
        return original_verify(*args, **kwargs)

    monkeypatch.setattr(release_check, "snapshot_from_endpoints", snapshot_error)
    monkeypatch.setattr(release_check, "verify_released", track_verify)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert verifier_calls == []
    assert result.sides[0].pre_stop is None
    assert result.sides[0].release is not None and result.sides[0].release.released is False
    _assert_candidate_events(report, [
        ("side.snapshot", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
        ("side.release_result", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
    ])


def test_malformed_suite_endpoints_are_released_as_unknown(tmp_path, monkeypatch):
    env = _env(tmp_path)
    original_write = suites._write_json
    injected = KeyboardInterrupt("after suite output")

    def malformed_endpoints(path, document):
        if Path(path).name == suites.REPORT_ENDPOINTS:
            Path(path).parent.mkdir(parents=True, exist_ok=True)
            Path(path).write_text("{", encoding="utf-8")
            return
        return original_write(path, document)

    monkeypatch.setattr(suites, "_write_json", malformed_endpoints)
    env.functest.after_root_report_before_return = lambda *_args: (_ for _ in ()).throw(injected)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    side = next(item for item in report["sides"] if item["label"] == "A")
    assert side["release"]["released"] is False
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert (tmp_path / "out" / "r1-A" / "report" / "endpoints.json").read_text(encoding="utf-8") == "{"


def test_suite_endpoint_write_error_is_recorded_before_release_error(tmp_path, monkeypatch):
    env = _env(tmp_path)
    original_write = suites._write_json

    def fail_endpoint(path, document):
        if Path(path).name == suites.REPORT_ENDPOINTS:
            raise OSError("endpoint write failed")
        return original_write(path, document)

    monkeypatch.setattr(suites, "_write_json", fail_endpoint)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert not _functest(env) or {call["side"] for call in _functest(env)} == {"A"}
    _assert_candidate_events(report, [
        ("side.suite_status", 1, "A", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "block_sides"),
        ("side.release_result", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
        ("run.output_inventory", None, None, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "none"),
    ])
    assert not [call for call in _functest(env) if call["side"] == "B"]


def test_suite_endpoint_partial_write_is_visible_before_release_diagnosis(tmp_path, monkeypatch):
    env = _env(tmp_path)
    original_write = suites._write_json
    interruption_state = {"partial_at_throw": False}

    def interrupt_after_partial_endpoint(path, document):
        if Path(path).name == suites.REPORT_ENDPOINTS:
            Path(path).parent.mkdir(parents=True, exist_ok=True)
            Path(path).write_text("{", encoding="utf-8")
            interruption_state["partial_at_throw"] = Path(path).read_text(encoding="utf-8") == "{"
            raise OSError("endpoint write interrupted after partial bytes")
        return original_write(path, document)

    monkeypatch.setattr(suites, "_write_json", interrupt_after_partial_endpoint)
    result = _run(tmp_path, env)
    report = _report(result)

    assert interruption_state["partial_at_throw"]
    assert (tmp_path / "out" / "r1-A" / "report" / "endpoints.json").read_text(encoding="utf-8") == "{"
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert report["sides"][0]["release"]["released"] is False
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
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert [round_.round for round_ in res.rounds] == [1]
    assert {(call["side"], call["round"]) for call in _functest(env)} == {("A", "1")}
    report = _report(res)
    _assert_a_release_status_and_event_order(report)
    assert not any(event["round"] == 2 for event in report["events"])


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
    assert report["reason_code"] is None
    assert any(row["round"] == 1 for row in report["product_failures"])


@pytest.mark.parametrize("baseline", ["pass", "fail"], ids=["r1-pass", "r1-established-fail"])
@pytest.mark.parametrize("side", ["B", "A"], ids=["r2-b", "r2-a"])
@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_second_round_side_preflight_uses_same_coordinate_and_keeps_winning_round_reason(
    tmp_path, monkeypatch, baseline, side, exception_kind,
):
    env = _env(
        tmp_path,
        reverify=True,
        b_product_fail_rounds=(1,) if baseline == "fail" else (),
    )
    injected, exception_type = _differential_exception(exception_kind)
    state = _inject_exception_at(
        monkeypatch,
        env,
        "manifest.verify_frozen",
        injected,
        round_number=2,
        side_label=side,
    )
    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(type(injected)) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None
    report = _report(result) if result is not None else json.loads(
        (tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8")
    )

    assert state["injected"]
    expected_result = (
        ("FAIL", None) if baseline == "fail" else
        ("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT") if exception_kind == "runtime-error" else
        ("ABORTED", "HARNESS_ABORTED") if exception_kind == "keyboard-interrupt" else
        ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    )
    if result is not None:
        assert (result.verdict, result.reason_code) == expected_result
    failure_sources = env.failure_sources("B", 1) if baseline == "fail" else []
    expected_events = []
    for _source in failure_sources:
        expected_events.append(_oracle_event(
            len(expected_events) + 1, "FAIL", None, round=1, side="B", point="side.collect_findings",
            kind="finding", use="finding",
        ))
    expected_events.append(_oracle_event(
        len(expected_events) + 1, "FAIL" if baseline == "fail" else "PASS",
        None, round=1, point="round.combine", kind="decision", use="round_combine",
    ))
    expected_events.append(_oracle_event(
        len(expected_events) + 1,
        "INFRA_ERROR" if exception_kind != "keyboard-interrupt" else "ABORTED",
        {"runtime-error": "HARNESS_MANIFEST_DRIFT", "keyboard-interrupt": "HARNESS_ABORTED",
         "system-exit": "HARNESS_SUITE_INFRA_ERROR"}[exception_kind],
        round=2, side=side, point="side.verify_frozen", kind="exception",
        stop="block_sides" if exception_kind == "runtime-error" else "stop_run",
        use="round_abort", exception_type=exception_type,
    ))
    _assert_public_events_match_oracle(report, expected_events, (("A", "B"), ("B", "A")))
    event = next(event for event in report["events"]
                 if event["point"] == "side.verify_frozen" and event["round"] == 2
                 and event["side"] == side and event["exception_type"] == exception_type)
    assert event["exception_type"] == exception_type
    assert not [call for call in _functest(env) if call["round"] == "2" and call["side"] == side]


def test_second_round_real_command_interrupt_releases_and_stops_next_side(tmp_path):
    env = _env(tmp_path, reverify=True)
    interruption = KeyboardInterrupt("round two command interruption")
    injected_calls = []

    def interrupt_after_run_files(phase, argv, call_env, side, round_, run_index):
        if side == "B" and round_ == 2:
            injected_calls.append((phase, side, round_, run_index, tuple(argv)))
            raise interruption

    env.functest.after_run_files_before_root_report = interrupt_after_run_files
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    assert injected_calls and injected_calls[0][0] == "after_run_files_before_root_report"
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    side_b2 = next(row for row in report["sides"] if row["label"] == "B" and row["round"] == 2)
    assert side_b2["release"]["released"] is True
    assert (report["verdict"], report["reason_code"]) == ("ABORTED", "HARNESS_ABORTED")
    assert not [call for call in _functest(env) if call["round"] == "2" and call["side"] == "A"]
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "PASS", None, round=1, point="round.combine", kind="decision",
                      use="round_combine"),
        _oracle_event(2, "ABORTED", "HARNESS_ABORTED", round=2, side="B",
                      point="side.suite", kind="exception", stop="stop_run",
                      use="round_abort", exception_type="KeyboardInterrupt"),
    ], (("A", "B"), ("B", "A")))


def test_second_round_collect_errors_retry_then_continue_without_erasing_first_fail(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(1,))
    original = ab_diff.collect_side_findings
    calls = 0

    def fail_round_two_a_twice(*args, **kwargs):
        nonlocal calls
        if kwargs.get("side") == "a" and kwargs.get("round") == 2:
            calls += 1
            raise OSError(f"round two collect attempt {calls}")
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_diff, "collect_side_findings", fail_round_two_a_twice)
    result = _run(tmp_path, env)
    report = _report(result)

    assert calls == 2
    assert (result.verdict, result.reason_code) == ("FAIL", None)
    assert len(result.rounds) == 2
    assert {call["side"] for call in _functest(env) if call["round"] == "2"} == {"A", "B"}
    events = [event for event in report["events"] if event["point"] == "side.collect_findings"
              and event["round"] == 2 and event["side"] == "A"]
    assert len(events) == 2
    assert all(event["verdict"] == "INFRA_ERROR"
               and event["reason_code"] == "HARNESS_COMPARATOR_ERROR" for event in events)
    expected = []
    for _source in env.failure_sources("B", 1):
        expected.append(_oracle_event(
            len(expected) + 1, "FAIL", None, round=1, side="B",
            point="side.collect_findings", kind="finding", use="finding",
        ))
    expected.append(_oracle_event(len(expected) + 1, "FAIL", None, round=1,
                                  point="round.combine", kind="decision", use="round_combine"))
    expected.extend([
        _oracle_event(len(expected) + 1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR",
                      round=2, side="A", point="side.collect_findings", kind="exception",
                      use="run_only", attempt=1, exception_type="OSError"),
        _oracle_event(len(expected) + 2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR",
                      round=2, side="A", point="side.collect_findings", kind="exception",
                      use="run_only", attempt=2, exception_type="OSError"),
        _oracle_event(len(expected) + 3, "PASS", None, round=2,
                      point="round.combine", kind="decision", use="round_combine"),
    ])
    _assert_public_events_match_oracle(report, expected, (("A", "B"), ("B", "A")))


def test_comparison_error_in_first_round_does_not_block_second_round_comparison(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True)
    calls = []

    def fail_both_comparisons(*args, **kwargs):
        calls.append(len(calls) + 1)
        raise OSError("comparison unavailable")

    monkeypatch.setattr(ab_diff, "diff_l15", fail_both_comparisons)
    result = _run(tmp_path, env)
    report = _report(result)

    assert calls == [1, 2]
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert [round_.round for round_ in result.rounds] == [1, 2]
    comparison_events = [event for event in report["events"]
                         if event["point"] == "round.diff_l15"]
    assert [event["round"] for event in comparison_events] == [1, 2]
    assert all(event["reason_code"] == "HARNESS_COMPARATOR_ERROR" for event in comparison_events)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1,
                      point="round.diff_l15", kind="exception", use="round_comparator",
                      exception_type="OSError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=2,
                      point="round.diff_l15", kind="exception", use="round_comparator",
                      exception_type="OSError"),
    ], (("A", "B"), ("B", "A")))


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt"])
def test_second_round_release_realpath_failure_is_recorded_and_prevents_pass(
    tmp_path, monkeypatch, exception_kind,
):
    env = _env(tmp_path, reverify=True)
    injected = RuntimeError("realpath failed") if exception_kind == "runtime-error" else KeyboardInterrupt("realpath interrupted")
    original = os.path.realpath
    target_path = os.fspath(env.side("B").daemon_exe)
    original_release_paths = suites.release_match_paths
    state = {"injected": False, "target_round_seen": False}

    def count_second_round_b_release_paths(manifest, side):
        result = original_release_paths(manifest, side)
        context = ab_runner._current_event_context()
        if side.label == "B" and context is not None and context[0] == 2:
            state["target_round_seen"] = True
        return result

    def fail_second_b_realpath(path, *args, **kwargs):
        if (state["target_round_seen"] and os.fspath(path) == target_path
                and not state["injected"]):
            state["injected"] = True
            raise injected
        return original(path, *args, **kwargs)

    monkeypatch.setattr(suites, "release_match_paths", count_second_round_b_release_paths)
    monkeypatch.setattr(os.path, "realpath", fail_second_b_realpath)
    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(KeyboardInterrupt) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None

    assert state["injected"]
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    expected = ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert (report["verdict"], report["reason_code"]) == expected
    assert result is None or (result.verdict, result.reason_code) == expected
    cause = next(event for event in report["events"]
                 if event["point"] == "side.release_match_paths"
                 and event["round"] == 2 and event["side"] == "B")
    failed_release = next(event for event in report["events"]
                          if event["point"] == "side.release_result"
                          and event["round"] == 2 and event["side"] == "B"
                          and event["verdict"] == "INFRA_ERROR")
    assert failed_release["kind"] == "derived"
    assert failed_release["cause_seq"] == cause["seq"]
    assert cause["seq"] < failed_release["seq"]
    assert not any(event["round"] == 2 and event["side"] == "A" for event in report["events"])
    expected = [
        _oracle_event(1, "PASS", None, round=1, point="round.combine", kind="decision",
                      use="round_combine"),
        _oracle_event(2, "ABORTED" if exception_kind == "keyboard-interrupt" else "INFRA_ERROR",
                      "HARNESS_ABORTED" if exception_kind == "keyboard-interrupt"
                      else "HARNESS_RELEASE_UNCONFIRMED",
                      round=2, side="B", point="side.release_match_paths", kind="exception",
                      stop="stop_run" if exception_kind == "keyboard-interrupt" else "block_sides",
                      use="round_abort", exception_type=type(injected).__name__),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=2, side="B",
                      point="side.release_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=2),
    ]
    _assert_public_events_match_oracle(report, expected, (("A", "B"), ("B", "A")))
    assert not any(event["round"] == 2 and event["point"] == "round.combine"
                   and event["verdict"] == "PASS" for event in report["events"])


def test_pass_reducer_requires_each_planned_round_to_pass():
    """主流程漏掉比較完成事實時，PASS reducer 不能接受不完整的計畫輪。"""
    event = {
        "seq": 1, "kind": "decision", "point": "round.combine", "round": 1, "side": None,
        "attempt": 1, "verdict": "PASS", "reason_code": None, "stop": "none", "cause_seq": None,
        "exception_type": None, "_reason_use": "round_combine",
    }
    with pytest.raises(ValueError, match="planned round lacks a completed PASS comparison"):
        ab_runner._reduce_events([event], planned_orders=(("A", "B"), ("B", "A")))


def test_unexplained_missing_planned_round_is_emitted_before_reduction(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True)

    def omit_comparison(manifest, progress, sides, state, root, out_dir, trusted_pair_map):
        return ab_runner.RoundResult(progress.round, progress.order, None, "PASS", None, ())

    monkeypatch.setattr(ab_runner, "_compare_round", omit_comparison)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    incomplete = [event for event in report["events"] if event["point"] == "run.run_incomplete"]
    assert len(incomplete) == 1
    assert incomplete[0]["kind"] == "derived"
    assert incomplete[0]["verdict"] == "INFRA_ERROR"


def test_second_round_abort_reason_is_used_for_a_new_fail_but_not_old_fail(tmp_path):
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(2,))
    interruption = KeyboardInterrupt("second-round A interruption")

    def interrupt_a_round_two(phase, _argv, _call_env, side, round_, _run_index):
        if side == "A" and round_ == 2:
            raise interruption

    env.functest.after_run_files_before_root_report = interrupt_a_round_two
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))

    assert (report["verdict"], report["reason_code"]) == ("FAIL", "HARNESS_ABORTED")
    assert any(row["round"] == 2 for row in report["product_failures"])
    assert any(call["round"] == "2" and call["side"] == "B" for call in _functest(env))
    assert any(call["round"] == "2" and call["side"] == "A" for call in _functest(env))
    abort_event = next(event for event in report["events"]
                       if event["round"] == 2 and event["side"] == "A"
                       and event["verdict"] == "ABORTED")
    assert abort_event["reason_code"] == "HARNESS_ABORTED"
    second_b = next(side for side in report["sides"] if side["label"] == "B" and side["round"] == 2)
    assert second_b["release"] is not None
    expected = [_oracle_event(1, "PASS", None, round=1, point="round.combine",
                              kind="decision", use="round_combine")]
    for _source in env.failure_sources("B", 2):
        expected.append(_oracle_event(
            len(expected) + 1, "FAIL", None, round=2, side="B",
            point="side.collect_findings", kind="finding", use="finding",
        ))
    expected.append(_oracle_event(len(expected) + 1, "ABORTED", "HARNESS_ABORTED",
                                  round=2, side="A", point="side.suite", kind="exception",
                                  stop="stop_run", use="round_abort",
                                  exception_type="KeyboardInterrupt"))
    _assert_public_events_match_oracle(report, expected, (("A", "B"), ("B", "A")))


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


def test_report_serializes_once_and_attributes_second_dump_failure(tmp_path, monkeypatch):
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    original_write = jsonio.atomic_write_text
    original_dumps = jsonio.dumps_report
    original_emit = ab_runner._emit_exception
    dump_attempts = []
    report_errors = []
    write_attempts = []
    emitted_journal = []

    def fail_first_write(path, content):
        write_attempts.append(content)
        if len(write_attempts) == 1:
            raise OSError("first atomic write failed")
        return original_write(path, content)

    def fail_second_dump(report):
        context = ab_runner._current_event_context()
        dump_attempts.append(context)
        if context == (None, None, "run.report_dumps", 2):
            raise OSError("second serialization failed")
        return original_dumps(report)

    def capture_report_error(state, point, exc, **kwargs):
        if point.startswith("run.report_"):
            report_errors.append((point, kwargs.get("attempt")))
        event = original_emit(state, point, exc, **kwargs)
        if point.startswith("run.report_"):
            emitted_journal.append([dict(row) for row in state.journal.events])
        return event

    monkeypatch.setattr(jsonio, "atomic_write_text", fail_first_write)
    monkeypatch.setattr(jsonio, "dumps_report", fail_second_dump)
    monkeypatch.setattr(ab_runner, "_emit_exception", capture_report_error)
    with pytest.raises(RuntimeError, match="second serialization failed"):
        _run(tmp_path, env)

    assert [item[3] for item in dump_attempts] == [1, 2]
    assert len(write_attempts) == 1
    assert report_errors == [("run.report_atomic_write", 1), ("run.report_dumps", 2)]
    assert not (tmp_path / "out" / "ab-report.json").exists()
    _assert_run_journal_matches_oracle(emitted_journal[-1], [
        _oracle_event(1, "PASS", None, round=1, point="round.combine",
                      kind="decision", use="round_combine"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.report_atomic_write", kind="exception", use="run_only",
                      attempt=1, exception_type="OSError"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.report_dumps", kind="exception", use="run_only",
                      attempt=2, exception_type="OSError"),
    ], (("A", "B"),))


def test_report_point_resets_for_cross_stage_retry(tmp_path, monkeypatch):
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    original_build = ab_runner._build_report
    original_dumps = jsonio.dumps_report
    original_emit = ab_runner._emit_exception
    errors = []
    dumps = []
    emitted_journal = []

    def fail_second_build(*args, **kwargs):
        context = ab_runner._current_event_context()
        if context == (None, None, "run.report_build", 2):
            raise OSError("second report build failed")
        return original_build(*args, **kwargs)

    def fail_first_dump(report):
        context = ab_runner._current_event_context()
        dumps.append(context)
        if context == (None, None, "run.report_dumps", 1):
            raise OSError("first dump failed")
        return original_dumps(report)

    def capture_report_error(state, point, exc, **kwargs):
        if point.startswith("run.report_"):
            errors.append((point, kwargs.get("attempt")))
        event = original_emit(state, point, exc, **kwargs)
        if point.startswith("run.report_"):
            emitted_journal.append([dict(row) for row in state.journal.events])
        return event

    monkeypatch.setattr(ab_runner, "_build_report", fail_second_build)
    monkeypatch.setattr(jsonio, "dumps_report", fail_first_dump)
    monkeypatch.setattr(ab_runner, "_emit_exception", capture_report_error)
    with pytest.raises(RuntimeError, match="second report build failed"):
        _run(tmp_path, env)

    assert dumps == [(None, None, "run.report_dumps", 1)]
    assert errors == [("run.report_dumps", 1), ("run.report_build", 2)]
    assert not (tmp_path / "out" / "ab-report.json").exists()
    _assert_run_journal_matches_oracle(emitted_journal[-1], [
        _oracle_event(1, "PASS", None, round=1, point="round.combine",
                      kind="decision", use="round_combine"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.report_dumps", kind="exception", use="run_only",
                      attempt=1, exception_type="OSError"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.report_build", kind="exception", use="run_only",
                      attempt=2, exception_type="OSError"),
    ], (("A", "B"),))


def test_run_finished_timestamp_fallback_failure_is_recorded_and_keeps_first_interrupt(tmp_path, monkeypatch):
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    injected = KeyboardInterrupt("finish timestamp interrupted")

    def now():
        context = ab_runner._current_event_context()
        if context is not None and context[2] == "run.finished_at":
            raise injected
        return "2026-12-03T00:00:00+00:00"

    monkeypatch.setattr(jsonio, "utc_now_iso", lambda: (_ for _ in ()).throw(OSError("timestamp fallback failed")))
    with pytest.raises(KeyboardInterrupt) as excinfo:
        clock = fakes.FakeClock()
        with env.frozen_checks():
            ab_runner.run_ab(
                env.manifest, out_dir=tmp_path / "out", repo_root=env.repo,
                run=env.runner, spawn=env.runner.spawn, probe=fakes_suites.RecordingProbe(),
                clock=clock.now, sleep=clock.sleep, now=now,
            )
    assert excinfo.value is injected

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    first = next(event for event in report["events"] if event["point"] == "run.finished_at")
    fallback = next(event for event in report["events"] if event["point"] == "run.finished_at_fallback")
    assert first["exception_type"] == "KeyboardInterrupt"
    assert fallback["exception_type"] == "OSError"
    assert first["seq"] < fallback["seq"]
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert report["finished_at"] == report["started_at"]
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "PASS", None, round=1, point="round.combine",
                      kind="decision", use="round_combine"),
        _oracle_event(2, "ABORTED", "HARNESS_ABORTED", point="run.finished_at",
                      kind="exception", stop="stop_run", use="run_only",
                      exception_type="KeyboardInterrupt"),
        _oracle_event(3, "ABORTED", "HARNESS_ABORTED", point="run.finished_at",
                      kind="exception", stop="stop_run", use="run_only", attempt=2,
                      exception_type="KeyboardInterrupt"),
        _oracle_event(4, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.finished_at_fallback", kind="exception", stop="none",
                      use="run_only", exception_type="OSError"),
    ], (("A", "B"),))


@pytest.mark.parametrize(
    ("first_kind", "second_kind"),
    [
        pytest.param("runtime-error", "keyboard-interrupt", id="g-then-k"),
        pytest.param("keyboard-interrupt", "runtime-error", id="k-then-g"),
        pytest.param("runtime-error", "system-exit", id="g-then-s"),
        pytest.param("system-exit", "runtime-error", id="s-then-g"),
    ],
)
def test_report_build_cross_attempt_pairs_match_oracle_and_reraise_first_non_general(
    tmp_path, monkeypatch, first_kind, second_kind,
):
    """§8.3 報告重試 G↔K/S：每次失敗即記錄；無報告時以 journal 和 reducer 精確驗證。"""
    env = _env(tmp_path)
    exceptions = {
        "runtime-error": RuntimeError("report build failed"),
        "keyboard-interrupt": KeyboardInterrupt("report build interrupted"),
        "system-exit": SystemExit("private report path"),
    }
    first, second = exceptions[first_kind], exceptions[second_kind]
    emitted_journals = []
    original_emit = ab_runner._emit_exception

    def capture_emitted_journal(state, point, exc, **kwargs):
        event = original_emit(state, point, exc, **kwargs)
        if point == "run.report_build":
            emitted_journals.append((event["attempt"], [dict(row) for row in state.journal.events]))
        return event

    def fail_build_on_each_attempt(*_args, **_kwargs):
        context = ab_runner._current_event_context()
        if context == (None, None, "run.report_build", 1):
            raise first
        if context == (None, None, "run.report_build", 2):
            raise second
        raise AssertionError(f"unexpected report-build context: {context!r}")

    monkeypatch.setattr(ab_runner, "_emit_exception", capture_emitted_journal)
    monkeypatch.setattr(ab_runner, "_build_report", fail_build_on_each_attempt)
    expected_rethrow = first if first_kind != "runtime-error" else second
    with pytest.raises(type(expected_rethrow)) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is expected_rethrow
    assert [attempt for attempt, _journal in emitted_journals] == [1, 2]
    journal = emitted_journals[-1][1]

    def expected_exception(kind):
        if kind == "runtime-error":
            return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "none", "RuntimeError"
        if kind == "keyboard-interrupt":
            return "ABORTED", "HARNESS_ABORTED", "stop_run", "KeyboardInterrupt"
        return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run", "SystemExit"

    expected = [
        _oracle_event(1, "PASS", None, round=1, point="round.combine",
                      kind="decision", use="round_combine"),
    ]
    for attempt, kind in enumerate((first_kind, second_kind), start=1):
        verdict, reason, stop, exception_type = expected_exception(kind)
        expected.append(_oracle_event(
            len(expected) + 1, verdict, reason, point="run.report_build", kind="exception",
            stop=stop, use="run_only", attempt=attempt, exception_type=exception_type,
        ))
    _assert_run_journal_matches_oracle(journal, expected, (("A", "B"),))
    assert not (tmp_path / "out" / "ab-report.json").exists()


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


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt"])
def test_t7_difference_fail_is_emitted_before_combine_failure(
    tmp_path, monkeypatch, exception_kind,
):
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
            manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, sort_keys=True) + "\n",
                                     encoding="utf-8")
        return run_dir

    monkeypatch.setattr(env.functest, "_write_run", write_run)
    injected = (RuntimeError("combine failed") if exception_kind == "runtime-error"
                else KeyboardInterrupt("combine interrupted"))
    monkeypatch.setattr(ab_verdict, "combine", lambda *_args, **_kwargs: (_ for _ in ()).throw(injected))

    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(KeyboardInterrupt) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None

    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    expected = ("FAIL", "HARNESS_COMPARATOR_ERROR") if exception_kind == "runtime-error" \
        else ("FAIL", "HARNESS_ABORTED")
    assert (report["verdict"], report["reason_code"]) == expected
    assert result is None or (result.verdict, result.reason_code) == expected
    t7_failure = next(event for event in report["events"]
                      if event["point"] == "round.collect_product_failures"
                      and event["kind"] == "finding" and event["verdict"] == "FAIL")
    combine_error = next(event for event in report["events"]
                         if event["point"] == "round.combine"
                         and event["exception_type"] == type(injected).__name__)
    assert t7_failure["seq"] < combine_error["seq"]
    assert any(row["side"] == "b" and row["case"] == case_id
               for row in report["product_failures"])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "FAIL", None, round=1, side="B",
                      point="round.collect_product_failures", kind="finding", use="finding"),
        _oracle_event(
            2,
            "INFRA_ERROR" if exception_kind == "runtime-error" else "ABORTED",
            "HARNESS_COMPARATOR_ERROR" if exception_kind == "runtime-error" else "HARNESS_ABORTED",
            round=1,
            point="round.combine",
            kind="exception",
            stop="none" if exception_kind == "runtime-error" else "stop_run",
            use="round_comparator" if exception_kind == "runtime-error" else "round_abort",
            exception_type="RuntimeError" if exception_kind == "runtime-error" else "KeyboardInterrupt",
        ),
    ], (("A", "B"),))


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


def test_ab_report_v2_events_are_bounded_and_decision_is_traceable(tmp_path, monkeypatch):
    secret = "serialwrap-event-secret-value"
    monkeypatch.setenv("SERIALWRAP_EVENT_SECRET", secret)
    env = _env(tmp_path)
    result = _run(tmp_path, env)
    report = _report(result)

    assert report["schema_version"] == 2
    assert report["decision"] == {
        "verdict": result.verdict,
        "reason_code": result.reason_code,
        "winner_seq": report["decision"]["winner_seq"],
        "reason_seq": report["decision"]["reason_seq"],
    }
    assert report["decision"]["winner_seq"] is not None
    assert report["decision"]["reason_seq"] is not None
    assert report["events"]
    expected_keys = {
        "seq", "kind", "point", "round", "side", "attempt", "verdict", "reason_code",
        "stop", "cause_seq", "exception_type",
    }
    for event in report["events"]:
        assert expected_keys <= set(event)
        assert set(event) <= expected_keys | {"exit_code"}
        if event["exception_type"] == "SystemExit":
            assert "exit_code" in event and (event["exit_code"] is None or isinstance(event["exit_code"], int))
        else:
            assert "exit_code" not in event
    assert [event["seq"] for event in report["events"]] == list(range(1, len(report["events"]) + 1))

    def reason_use(event):
        if event["point"] == "round.combine":
            return "round_combine"
        if event["kind"] == "finding":
            return "finding"
        if event["round"] is not None and event["stop"] in {"block_sides", "stop_run"}:
            return "round_abort"
        if event["round"] is not None and event["point"].startswith("round.") \
                and event["exception_type"] is not None:
            return "round_comparator"
        return "run_only"

    oracle_events = [
        {"seq": event["seq"], "verdict": event["verdict"], "reason_code": event["reason_code"],
         "round": event["round"], "stop": event["stop"], "use": reason_use(event)}
        for event in report["events"]
    ]
    oracle = expected_decision(oracle_events)
    assert (report["decision"]["verdict"], report["decision"]["reason_code"],
            report["decision"]["winner_seq"], report["decision"]["reason_seq"]) == oracle[:4]

    # 既有報告欄位名稱及 JSON 型別持續相容。
    legacy_types = {
        "ab_manifest_sha256": str, "run_id": str, "layer": str, "platform": str,
        "stage": str, "contract_revision": str, "case_list_sha256": str,
        "case_lock_sha256": str, "required_cases_sha256": str, "required_case_set": str,
        "case_ids": list, "stage3_context": dict, "files": list, "tools": list,
        "dut": dict, "host": dict, "harness_identity": dict, "sides": list,
        "rounds": list, "product_failures": list, "baseline_failures": list,
        "unverified_failures": list, "safety_violations": list, "safety_findings": list,
        "verdict": str, "started_at": str, "finished_at": str, "notes": list,
    }
    for key, expected_type in legacy_types.items():
        assert isinstance(report[key], expected_type), key

    event_text = json.dumps(report["events"], ensure_ascii=False, sort_keys=True)
    out_dir = str(Path(result.report_path).parent)
    forbidden = [out_dir, str(env.repo.resolve()), os.environ.get("HOME", ""), secret,
                 "git -C", "rev-parse --verify HEAD", "runner.py", "--report-dir"]
    assert all(value not in event_text for value in forbidden if value)


@pytest.mark.parametrize("exception_kind", ["runtime-error-with-path", "system-exit-with-path"])
def test_report_events_never_serialize_exception_path_or_string_exit_code(
    tmp_path, monkeypatch, exception_kind,
):
    absolute = str((tmp_path / "private-exception-value").resolve())
    injected = (RuntimeError(f"failure at {absolute}") if exception_kind == "runtime-error-with-path"
                else SystemExit(absolute))
    original = ab_runner._build_report
    state = {"raised": False}

    def fail_report_build_once(*args, **kwargs):
        context = ab_runner._current_event_context()
        if context == (None, None, "run.report_build", 1) and not state["raised"]:
            state["raised"] = True
            raise injected
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_build_report", fail_report_build_once)
    env = _env(tmp_path)
    if exception_kind == "runtime-error-with-path":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(SystemExit) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None

    assert state["raised"]
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    event_text = json.dumps(report["events"], ensure_ascii=False, sort_keys=True)
    assert absolute not in event_text
    failure = next(event for event in report["events"] if event["point"] == "run.report_build"
                   and event["exception_type"] == type(injected).__name__)
    if exception_kind == "system-exit-with-path":
        assert "exit_code" not in failure
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert result is None or (result.verdict, result.reason_code) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )


def test_collect_error_then_continuation_cannot_produce_clean_result(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True)
    original = ab_diff.collect_side_findings
    calls = []

    def fail_a_first_attempt(*args, **kwargs):
        calls.append((kwargs.get("round"), kwargs.get("side")))
        if kwargs.get("round") == 1 and kwargs.get("side") == "a" and calls.count((1, "a")) == 1:
            raise OSError("private collection fixture error")
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_diff, "collect_side_findings", fail_a_first_attempt)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert len(result.rounds) == 2
    assert [(call["side"], int(call["round"])) for call in _functest(env)] == (
        [("A", 1)] * len(env.m.case_ids) + [("B", 1)] * len(env.m.case_ids)
        + [("B", 2)] * len(env.m.case_ids) + [("A", 2)] * len(env.m.case_ids)
    )
    assert any(event["point"] == "side.collect_findings" and event["verdict"] == "INFRA_ERROR"
               for event in report["events"])
    assert report["verdict"] != "PASS"


@pytest.mark.parametrize("case_id", [pytest.param("r8-clock-g-then-frozen-v", id="r8-clock-g-then-frozen-v")])
def test_r8_clock_g_then_frozen_v_uses_first_reason_and_records_both(tmp_path, monkeypatch, case_id):
    assert case_id == "r8-clock-g-then-frozen-v"
    env = _env(tmp_path)

    def boot_error():
        raise RuntimeError("private boot clock detail")

    monkeypatch.setattr(release_check, "boot_ticks_now", boot_error)
    monkeypatch.setattr(ab_manifest, "verify_frozen", lambda *_args, **_kwargs: ["required case missing: absent"])
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert not _functest(env)
    events = report["events"]
    boot = next(event for event in events if event["point"] == "run.boot_ticks")
    frozen = next(event for event in events if event["point"] == "run.verify_frozen")
    assert boot["seq"] < frozen["seq"]
    assert (boot["verdict"], boot["reason_code"]) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert (frozen["verdict"], frozen["reason_code"]) == ("INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE")
    assert "private boot clock detail" not in json.dumps(events, ensure_ascii=False)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", point="run.boot_ticks",
                      kind="exception", stop="block_sides", use="run_only", exception_type="RuntimeError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE", point="run.verify_frozen",
                      kind="value", stop="block_sides", use="run_only"),
    ])


@pytest.mark.parametrize(
    "case_id", [pytest.param("r8-collect-g-recovered-then-release-v", id="r8-collect-g-recovered-then-release-v")]
)
def test_r8_collect_g_recovered_then_release_v_keeps_earlier_reason(tmp_path, monkeypatch, case_id):
    assert case_id == "r8-collect-g-recovered-then-release-v"
    env = _env(tmp_path)
    original = ab_diff.collect_side_findings
    calls = 0

    def collect_a_once_with_error(*args, **kwargs):
        nonlocal calls
        if kwargs.get("side") == "a" and kwargs.get("round") == 1:
            calls += 1
            if calls == 1:
                raise OSError("private collection fixture error")
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_diff, "collect_side_findings", collect_a_once_with_error)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(), None]})
    result = _run(tmp_path, env, probe)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert calls == 2
    assert next(side for side in result.sides if side.label == "A").abort_code == "HARNESS_RELEASE_UNCONFIRMED"
    assert not [call for call in _functest(env) if call["side"] == "B"]
    collect = next(event for event in report["events"]
                   if event["point"] == "side.collect_findings" and event["verdict"] == "INFRA_ERROR")
    release = next(event for event in report["events"]
                   if event["point"] == "side.release_result" and event["verdict"] == "INFRA_ERROR")
    assert collect["seq"] < release["seq"]
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", use="run_only",
                      exception_type="OSError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="value", stop="block_sides",
                      use="round_abort"),
    ], (("A", "B"),))


def test_triple_boot_g_frozen_v_inventory_g_keeps_first_infra_reason(tmp_path, monkeypatch):
    env = _env(tmp_path)
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: (_ for _ in ()).throw(RuntimeError("clock")))
    monkeypatch.setattr(ab_manifest, "verify_frozen", lambda *_args, **_kwargs: ["required case missing: x"])
    monkeypatch.setattr(ab_runner, "_output_files", lambda *_args, **_kwargs: (_ for _ in ()).throw(OSError("walk")))
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert report["rounds"] == []
    _assert_candidate_events(report, [
        ("run.boot_ticks", None, None, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
        ("run.verify_frozen", None, None, "INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE", "block_sides"),
        ("run.output_inventory", None, None, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "none"),
    ])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", point="run.boot_ticks",
                      kind="exception", stop="block_sides", use="run_only", exception_type="RuntimeError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE", point="run.verify_frozen",
                      kind="value", stop="block_sides", use="run_only"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", point="run.output_inventory",
                      kind="exception", use="run_only", exception_type="OSError"),
    ])


def test_pair_boot_g_then_global_frozen_g_keeps_first_infra_reason(tmp_path, monkeypatch):
    """§8.3 同級 G→G：boot clock 後 frozen 仍是可達接點，較早原因勝出。"""
    env = _env(tmp_path)

    def fail_boot_ticks():
        raise OSError("boot tick unavailable")

    def fail_frozen(*_args, **_kwargs):
        raise OSError("global frozen unavailable")

    monkeypatch.setattr(release_check, "boot_ticks_now", fail_boot_ticks)
    monkeypatch.setattr(ab_manifest, "verify_frozen", fail_frozen)
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == (
        "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
    )
    assert not _functest(env)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", point="run.boot_ticks",
                      kind="exception", stop="block_sides", use="run_only",
                      exception_type="OSError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", point="run.verify_frozen",
                      kind="exception", stop="block_sides", use="run_only",
                      exception_type="OSError"),
    ])


def test_pair_release_false_then_inventory_g_keeps_first_infra_reason(tmp_path, monkeypatch):
    """§8.3 反向跨級 V→G：release 不確定後仍執行收尾列冊並記錄一般錯誤。"""
    env = _env(tmp_path)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(), None]})
    monkeypatch.setattr(
        ab_runner, "_output_files",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(OSError("inventory unavailable")),
    )
    result = _run(tmp_path, env, probe)
    report = _report(result)

    assert (result.verdict, result.reason_code) == (
        "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
    )
    assert not [call for call in _functest(env) if call["side"] == "B"]
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="value", stop="block_sides",
                      use="round_abort"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                      point="run.output_inventory", kind="exception", use="run_only",
                      exception_type="OSError"),
    ], (("A", "B"),))


def test_triple_collect_g_g_release_v_keeps_first_comparator_reason(tmp_path, monkeypatch):
    env = _env(tmp_path)
    monkeypatch.setattr(
        ab_diff, "collect_side_findings", lambda *_args, **_kwargs: (_ for _ in ()).throw(OSError("collect"))
    )
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(), None]})
    result = _run(tmp_path, env, probe)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert not [call for call in _functest(env) if call["side"] == "B"]
    _assert_candidate_events(report, [
        ("side.collect_findings", 1, "A", "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", "none"),
        ("side.collect_findings", 1, "A", "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", "none"),
        ("side.release_result", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
    ])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", use="run_only",
                      attempt=1, exception_type="OSError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", use="run_only",
                      attempt=2, exception_type="OSError"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="value", stop="block_sides",
                      use="round_abort"),
    ], (("A", "B"),))


def test_triple_collect_k_g_release_v_rethrows_k_and_reduces_all(tmp_path, monkeypatch):
    env = _env(tmp_path)
    errors = [KeyboardInterrupt("collect first"), RuntimeError("collect retry")]
    attempts = 0

    def fail_a_twice(*args, **kwargs):
        nonlocal attempts
        if kwargs.get("side") == "a":
            current = attempts
            attempts += 1
            if current < len(errors):
                raise errors[current]
        return {"failures": [], "unverified_failures": [], "safety_violations": []}

    monkeypatch.setattr(ab_diff, "collect_side_findings", fail_a_twice)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(), None]})
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env, probe)
    assert excinfo.value is errors[0]
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    _assert_candidate_events(report, [
        ("side.collect_findings", 1, "A", "ABORTED", "HARNESS_ABORTED", "stop_run"),
        ("side.collect_findings", 1, "A", "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", "none"),
        ("side.release_result", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
    ])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "ABORTED", "HARNESS_ABORTED", round=1, side="A",
                      point="side.collect_findings", kind="exception", stop="stop_run",
                      use="round_abort", attempt=1, exception_type="KeyboardInterrupt"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", use="run_only",
                      attempt=2, exception_type="RuntimeError"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="value", stop="block_sides",
                      use="round_abort"),
    ], (("A", "B"),))


def test_triple_collect_g_system_exit_release_v_rethrows_system_exit(tmp_path, monkeypatch):
    env = _env(tmp_path)
    injected = SystemExit(42)
    attempts = 0

    def fail_a_twice(*args, **kwargs):
        nonlocal attempts
        if kwargs.get("side") == "a":
            attempts += 1
            if attempts == 1:
                raise OSError("collect first")
            if attempts == 2:
                raise injected
        return {"failures": [], "unverified_failures": [], "safety_violations": []}

    monkeypatch.setattr(ab_diff, "collect_side_findings", fail_a_twice)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(), None]})
    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env, probe)
    assert excinfo.value is injected and excinfo.value.code == 42
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    _assert_candidate_events(report, [
        ("side.collect_findings", 1, "A", "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", "none"),
        ("side.collect_findings", 1, "A", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run"),
        ("side.release_result", 1, "A", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", "block_sides"),
    ])
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", use="run_only",
                      attempt=1, exception_type="OSError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", stop="stop_run",
                      use="round_abort", attempt=2, exception_type="SystemExit"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="value", stop="block_sides",
                      use="round_abort"),
    ], (("A", "B"),))


@pytest.mark.parametrize(
    ("first_point", "first_kind", "second_kind"),
    [
        pytest.param("release.verify_released", "keyboard-interrupt", "system-exit",
                     id="verify-k-then-cleanup-s"),
        pytest.param("release.snapshot_from_endpoints", "system-exit", "keyboard-interrupt",
                     id="snapshot-s-then-cleanup-k"),
    ],
)
def test_pair_release_and_cleanup_non_general_events_match_oracle(
    tmp_path, monkeypatch, first_point, first_kind, second_kind,
):
    """§8.3 K→S 與 S→K：只有當側 cleanup 繼續，derived cause_seq 各指向直接來源。"""
    env = _env(tmp_path)
    first = (KeyboardInterrupt("first K") if first_kind == "keyboard-interrupt"
             else SystemExit("first S path"))
    second = (KeyboardInterrupt("second K") if second_kind == "keyboard-interrupt"
              else SystemExit("second S path"))
    first_state = _inject_exception_at(
        monkeypatch, env, first_point, first, round_number=1, side_label="A",
    )
    second_state = _inject_exception_at(
        monkeypatch, env, "dut.cleanup_instance", second, round_number=1, side_label="A",
    )

    with pytest.raises(type(first)) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is first
    assert first_state["injected"] and second_state["injected"]

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    first_reason = (
        "HARNESS_ABORTED" if first_kind == "keyboard-interrupt" else "HARNESS_SUITE_INFRA_ERROR"
    )
    first_verdict = "ABORTED" if first_kind == "keyboard-interrupt" else "INFRA_ERROR"
    second_reason = (
        "HARNESS_ABORTED" if second_kind == "keyboard-interrupt" else "HARNESS_SUITE_INFRA_ERROR"
    )
    second_verdict = "ABORTED" if second_kind == "keyboard-interrupt" else "INFRA_ERROR"
    release_point = "side.verify_released" if first_point == "release.verify_released" else "side.snapshot"
    release_cause_kind = "exception"
    expected = [
        _oracle_event(1, first_verdict, first_reason, round=1, side="A", point=release_point,
                      kind=release_cause_kind, stop="stop_run", use="round_abort",
                      exception_type=type(first).__name__),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.release_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=1),
        _oracle_event(3, second_verdict, second_reason, round=1, side="A", point="side.cleanup",
                      kind="exception", stop="stop_run", use="round_abort",
                      exception_type=type(second).__name__),
    ]
    _assert_public_events_match_oracle(report, expected, (("A", "B"),))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR",
        "HARNESS_RELEASE_UNCONFIRMED" if first_kind == "keyboard-interrupt"
        else "HARNESS_SUITE_INFRA_ERROR",
    )
    assert not any(event["side"] == "B" for event in report["events"])


def test_pair_suite_status_value_then_collection_general_matches_oracle(tmp_path, monkeypatch):
    """§8.3 V→G：suite 回傳 INFRA 先 latch；本側純收集仍重試並保留比較器 G。"""
    env = _env(tmp_path)
    original_suite = suites.run_side
    original_collect = ab_diff.collect_side_findings
    collection_calls = []

    def return_infra_suite(*args, **kwargs):
        run = original_suite(*args, **kwargs)
        if args[1].label == "A":
            return replace(run, status="INFRA_ERROR", notes=("synthetic suite status",))
        return run

    def fail_first_a_collection(*args, **kwargs):
        collection_calls.append((kwargs.get("side"), kwargs.get("round")))
        if kwargs.get("side") == "a" and len(collection_calls) == 1:
            raise OSError("synthetic collection error")
        return original_collect(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", return_infra_suite)
    monkeypatch.setattr(ab_diff, "collect_side_findings", fail_first_a_collection)
    result = _run(tmp_path, env)
    report = _report(result)

    assert collection_calls == [("a", 1), ("a", 1)]
    assert not any(call["side"] == "B" for call in _functest(env))
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1, side="A",
                      point="side.suite_status", kind="value", stop="block_sides",
                      use="round_abort"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", stop="none",
                      use="run_only", attempt=1, exception_type="OSError"),
    ], (("A", "B"),))
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")


def test_pair_collection_keyboard_then_system_exit_matches_oracle(tmp_path, monkeypatch):
    """§8.3 K→S：同一 collect 重試各記一筆，第一個原物件重拋且 stop latch 不解除。"""
    env = _env(tmp_path)
    first = KeyboardInterrupt("first collection interrupt")
    second = SystemExit("second collection path")
    first_state = _inject_exception_at(
        monkeypatch, env, "diff.collect_side_findings", first,
        round_number=1, side_label="A", attempt_number=1,
    )
    second_state = _inject_exception_at(
        monkeypatch, env, "diff.collect_side_findings", second,
        round_number=1, side_label="A", attempt_number=2,
    )

    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is first
    assert first_state["injected"] and second_state["injected"]
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "ABORTED", "HARNESS_ABORTED", round=1, side="A",
                      point="side.collect_findings", kind="exception", stop="stop_run",
                      use="round_abort", attempt=1, exception_type="KeyboardInterrupt"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1, side="A",
                      point="side.collect_findings", kind="exception", stop="stop_run",
                      use="round_abort", attempt=2, exception_type="SystemExit"),
    ], (("A", "B"),))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert not any(event["side"] == "B" for event in report["events"])


def test_pair_suite_infra_value_then_cleanup_keyboard_matches_oracle(tmp_path, monkeypatch):
    """§8.3 V→K 跨級：suite INFRA 先 latch，cleanup K 仍獨立入冊並重拋。"""
    from tools.stage3 import dut_state

    env = _env(tmp_path)
    interrupt = KeyboardInterrupt("cleanup after suite INFRA")
    original_suite = suites.run_side
    original_cleanup = dut_state.cleanup_instance

    def return_infra_for_a(*args, **kwargs):
        run = original_suite(*args, **kwargs)
        if args[1].label == "A":
            return replace(run, status="INFRA_ERROR", notes=("synthetic suite INFRA",))
        return run

    def cleanup_then_interrupt(instance):
        result = original_cleanup(instance)
        if instance.side == "A" and instance.round == 1:
            raise interrupt
        return result

    monkeypatch.setattr(suites, "run_side", return_infra_for_a)
    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_then_interrupt)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interrupt
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))

    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1, side="A",
                      point="side.suite_status", kind="value", stop="block_sides",
                      use="round_abort"),
        _oracle_event(2, "ABORTED", "HARNESS_ABORTED", round=1, side="A",
                      point="side.cleanup", kind="exception", stop="stop_run",
                      use="round_abort", exception_type="KeyboardInterrupt"),
        _oracle_event(3, "ABORTED", "HARNESS_ABORTED", round=1, side="A",
                      point="side.cleanup", kind="exception", stop="stop_run",
                      use="round_abort", attempt=2, exception_type="KeyboardInterrupt"),
        _oracle_event(4, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.cleanup_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=3),
    ], (("A", "B"),))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert not any(event["side"] == "B" for event in report["events"])


def test_pair_report_build_two_distinct_interrupts_preserves_first_object_and_oracle(
    tmp_path, monkeypatch,
):
    """§8.3 K→K′ 報告重試：兩個不同原物件都入 journal，最早者重拋。

    雙事件格為固定列舉：release snapshot/verifier→cleanup 的 K/S 雙向、suite V→collect G、
    collect G→release V、boot G→frozen G、release V→inventory G、報告 build/dumps/write 的
    G↔K/S 與本格 K→K′；方向僅在設計允許的實際接點鏈上反轉。
    """
    first = KeyboardInterrupt("first report interrupt")
    second = KeyboardInterrupt("second report interrupt")
    env = _env(tmp_path)
    emitted_journal = []
    original_emit = ab_runner._emit_exception

    def capture_report_events(state, point, exc, **kwargs):
        event = original_emit(state, point, exc, **kwargs)
        if point == "run.report_build":
            emitted_journal.append([dict(row) for row in state.journal.events])
        return event

    def interrupt_both_build_attempts(*_args, **_kwargs):
        attempt = ab_runner._current_event_context()[3]
        raise first if attempt == 1 else second

    monkeypatch.setattr(ab_runner, "_emit_exception", capture_report_events)
    monkeypatch.setattr(ab_runner, "_build_report", interrupt_both_build_attempts)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is first and second is not first
    assert len(emitted_journal) == 2
    _assert_run_journal_matches_oracle(emitted_journal[-1], [
        _oracle_event(1, "PASS", None, round=1, point="round.combine",
                      kind="decision", use="round_combine"),
        _oracle_event(2, "ABORTED", "HARNESS_ABORTED", point="run.report_build",
                      kind="exception", stop="stop_run", use="run_only",
                      attempt=1, exception_type="KeyboardInterrupt"),
        _oracle_event(3, "ABORTED", "HARNESS_ABORTED", point="run.report_build",
                      kind="exception", stop="stop_run", use="run_only",
                      attempt=2, exception_type="KeyboardInterrupt"),
    ], (("A", "B"),))


def test_verified_safety_failure_comes_from_real_comparison_file(tmp_path):
    env = _env(tmp_path)
    case_id = env.product_fail_case
    assert case_id is not None
    env.functest.set(case_id, side="B", round=1, invariants=(("zero_tx_on_reject", "FAIL"),))
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("FAIL", None)
    safety = report["safety_findings"]
    assert safety
    side = next(item for item in result.sides if item.label == "B")
    comparison = side.report_dir / case_id / "bridge" / "0" / "comparison.json"
    assert comparison.is_file()
    assert any(item["verdict"] == "FAIL" for item in json.loads(comparison.read_text(encoding="utf-8"))["invariants"])


def test_verified_baseline_safety_failure_comes_from_real_comparison_file(tmp_path):
    env = _env(tmp_path)
    case_id = env.product_fail_case
    assert case_id is not None
    env.functest.set(case_id, side="A", round=1, invariants=(("zero_tx_on_reject", "FAIL"),))
    result = _run(tmp_path, env)
    report = _report(result)

    assert (result.verdict, result.reason_code) == ("FAIL", None)
    assert report["safety_findings"]
    side = next(item for item in result.sides if item.label == "A")
    comparison = side.report_dir / case_id / "bridge" / "0" / "comparison.json"
    assert comparison.is_file()
    assert any(item["verdict"] == "FAIL" for item in json.loads(comparison.read_text(encoding="utf-8"))["invariants"])


def test_malformed_collect_file_uses_real_parser_and_remains_comparator_infra(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True)
    original_collect = ab_diff.collect_side_findings
    calls = []

    def corrupt_then_parse(report_dir, **kwargs):
        if kwargs.get("side") == "a" and kwargs.get("round") == 1:
            comparison = next(Path(report_dir).glob("*/bridge/0/comparison.json"))
            comparison.write_text("{", encoding="utf-8")
            calls.append((kwargs.get("round"), kwargs.get("side"), comparison.read_text(encoding="utf-8")))
        return original_collect(report_dir, **kwargs)

    monkeypatch.setattr(ab_diff, "collect_side_findings", corrupt_then_parse)
    result = _run(tmp_path, env)
    report = _report(result)

    assert len(calls) == 1
    assert all(call[2] == "{" for call in calls)
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert len(result.rounds) == 2
    assert {call["round"] for call in _functest(env)} == {"1", "2"}
    collect_events = [event for event in report["events"]
                      if event["point"] == "side.collect_findings" and event["round"] == 1
                      and event["side"] == "A"]
    assert len(collect_events) == 1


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


def _inject_exception_at(
    monkeypatch, env, point: str, exception: BaseException, *, round_number=None, side_label=None, attempt_number=None,
):
    """以 (round, side, phase, attempt) 精確定位單次注入，不依賴全域呼叫序號。"""
    from tools.stage3 import ab_verdict, dut_state, jsonio

    aliases = {
        "context.copy": ("run.context_copy", None, None, 1),
        "harness.identity": ("run.harness_identity", None, None, 1),
        "release.boot_ticks": ("run.boot_ticks", None, None, 1),
        "runner.tool_revision": ("run.tool_revision", None, None, 1),
        "manifest.verify_frozen": ("side.verify_frozen", 1, "B", 1),
        "manifest.verify_frozen_global": ("run.verify_frozen", None, None, 1),
        "manifest.verify_frozen_a": ("side.verify_frozen", 1, "A", 1),
        "manifest.bundle_tree_global": ("run.bundle_tree", None, None, 1),
        "manifest.bundle_tree_pre_b": ("side.pre_bundle_tree", 1, "B", 1),
        "manifest.bundle_tree_post_release": ("side.post_bundle_tree", 1, "B", 1),
        "manifest.runtime_tree_post_release": ("side.post_runtime_tree", 1, "B", 1),
        "release.default_probe": ("run.default_probe", None, None, 1),
        "dut.fresh_instance": ("side.fresh_instance", 1, "B", 1),
        "dut.verify_clean": ("side.verify_clean", 1, "B", 1),
        "suites.run_side": ("side.suite", 1, "B", 1),
        "suites.verify_run_identity": ("side.verify_identity", 1, "B", 1),
        "suites.release_match_paths": ("side.release_match_paths", 1, "B", 1),
        "release.snapshot_from_endpoints": ("side.snapshot", 1, "B", 1),
        "release.verify_released": ("side.verify_released", 1, "B", 1),
        "dut.cleanup_instance": ("side.cleanup", 1, "B", 1),
        "manifest.required_cases": ("round.required_cases", 1, None, 1),
        "verdict.load_registered_changes": ("round.load_registered", 1, None, 1),
        "verdict.case_changes": ("round.case_changes", 1, None, 1),
        "diff.collect_side_findings": ("side.collect_findings", 1, "B", 1),
        "diff.diff_l15": ("round.diff_l15", 1, None, 1),
        "verdict.collect_product_failures": ("round.collect_product_failures", 1, None, 1),
        "verdict.combine": ("round.combine", 1, None, 1),
        "runner.run_side_call": ("runner.run_side_call", 1, "B", 1),
        "inventory.output_files": ("run.output_inventory", None, None, 1),
        "report.build": ("run.report_build", None, None, 1),
        "report.dumps": ("run.report_dumps", None, None, 1),
        "report.atomic_write": ("run.report_atomic_write", None, None, 1),
        "runner.timestamp_side_end": ("side.finished_at", 1, "A", 1),
        "runner.timestamp_side_start": ("side.started_at", 1, "A", 1),
        "runner.timestamp_run_start": ("run.started_at", None, None, 1),
        "runner.timestamp_run_end": ("run.finished_at", None, None, 1),
        "runner.timestamp_run_start_fallback": ("run.started_at_fallback", None, None, 1),
        "runner.timestamp_run_end_fallback": ("run.finished_at_fallback", None, None, 1),
        "runner.timestamp_side_start_b": ("side.started_at", 1, "B", 1),
        "runner.timestamp_side_end_b": ("side.finished_at", 1, "B", 1),
        "harness.identity_projection": ("run.identity_projection", None, None, 1),
        "manifest.bundle_tree_global_b": ("run.bundle_tree", None, None, 2),
        "manifest.runtime_tree_global": ("run.runtime_tree", None, None, 1),
        "manifest.runtime_tree_global_b": ("run.runtime_tree", None, None, 2),
        "manifest.runtime_tree_pre_b": ("side.pre_runtime_tree", 1, "B", 1),
        "release.realpath": ("side.release_match_paths", 1, "B", 1),
        "runner.collect_findings_projection": ("side.collect_findings_projection", 1, "A", 1),
        "runner.required_output_paths": ("run.output_inventory", None, None, 1),
        "runner.final_result": ("run.result_reduce", None, None, 1),
        "runner.final_result_fallback": ("run.result_reduce_fallback", None, None, 1),
        "runner.round_results_projection": ("run.round_results_projection", None, None, 1),
        "runner.result_object_projection": ("run.result_projection", None, None, 1),
        "runner.round_projection": ("round.projection", 1, None, 1),
        "runner.report_backfill": ("run.report_backfill", None, None, 1),
    }
    if point not in aliases:
        raise AssertionError(f"unknown fault point: {point}")
    phase, alias_round, side, attempt = aliases[point]
    target = (
        round_number if round_number is not None else alias_round,
        side_label if side_label is not None else side,
        phase,
        attempt_number if attempt_number is not None else attempt,
    )
    state = {"injected": False, "calls": 0, "target": target}

    def inject_if_target():
        current_fn = getattr(ab_runner, "_current_event_context", None)
        current = current_fn() if callable(current_fn) else None
        if current == target and not state["injected"]:
            state["injected"] = True
            state["calls"] += 1
            state["recorded_calls_at_injection"] = len(env.recorded())
            raise exception
        return False

    def patch(module, name, *, after=False):
        original = getattr(module, name)

        def wrapped(*args, **kwargs):
            if after:
                value = original(*args, **kwargs)
                inject_if_target()
                return value
            inject_if_target()
            return original(*args, **kwargs)

        monkeypatch.setattr(module, name, wrapped)

    point_map = {
        "context.copy": (ab_runner, "_copy_candidate_context", False),
        "harness.identity": (ab_runner, "_harness_identity", False),
        "release.boot_ticks": (release_check, "boot_ticks_now", False),
        "runner.tool_revision": (ab_runner, "_tool_revision", False),
        "manifest.verify_frozen": (ab_manifest, "verify_frozen", False),
        "manifest.verify_frozen_global": (ab_manifest, "verify_frozen", False),
        "manifest.verify_frozen_a": (ab_manifest, "verify_frozen", False),
        "manifest.bundle_tree_global": (ab_manifest, "bundle_tree_sha256", False),
        "manifest.bundle_tree_pre_b": (ab_manifest, "bundle_tree_sha256", False),
        "manifest.bundle_tree_post_release": (ab_manifest, "bundle_tree_sha256", False),
        "manifest.runtime_tree_post_release": (ab_manifest, "runtime_tree_sha256", False),
        "release.default_probe": (release_check, "default_probe", False),
        "dut.fresh_instance": (dut_state, "fresh_instance", False),
        "dut.verify_clean": (dut_state, "verify_clean", False),
        "suites.run_side": (suites, "run_side", False),
        "suites.verify_run_identity": (suites, "verify_run_identity", False),
        "suites.release_match_paths": (suites, "release_match_paths", False),
        "release.snapshot_from_endpoints": (release_check, "snapshot_from_endpoints", False),
        "release.verify_released": (release_check, "verify_released", False),
        "dut.cleanup_instance": (dut_state, "cleanup_instance", False),
        "manifest.required_cases": (ab_manifest, "required_cases", False),
        "verdict.load_registered_changes": (ab_verdict, "load_registered_changes", False),
        "verdict.case_changes": (ab_verdict, "case_changes", False),
        "diff.collect_side_findings": (ab_diff, "collect_side_findings", False),
        "diff.diff_l15": (ab_diff, "diff_l15", False),
        "verdict.collect_product_failures": (ab_verdict, "collect_product_failures", False),
        "verdict.combine": (ab_verdict, "combine", False),
        "runner.run_side_call": (ab_runner, "_run_side", True),
        "inventory.output_files": (ab_runner, "_output_files", False),
        "report.build": (ab_runner, "_build_report", False),
        "report.dumps": (jsonio, "dumps_report", False),
        "report.atomic_write": (jsonio, "atomic_write_text", False),
        "runner.timestamp_side_end": (ab_runner, "_timestamp", False),
        "runner.timestamp_side_start": (ab_runner, "_timestamp", False),
        "runner.timestamp_side_end_b": (ab_runner, "_timestamp", False),
        "runner.timestamp_side_start_b": (ab_runner, "_timestamp", False),
        "runner.timestamp_run_start": (ab_runner, "_timestamp", False),
        "runner.timestamp_run_end": (ab_runner, "_timestamp", False),
        "runner.timestamp_run_start_fallback": (jsonio, "utc_now_iso", False),
        "runner.timestamp_run_end_fallback": (jsonio, "utc_now_iso", False),
        "harness.identity_projection": (ab_runner, "_project_harness_identity", False),
        "manifest.bundle_tree_global_b": (ab_manifest, "bundle_tree_sha256", False),
        "manifest.runtime_tree_global": (ab_manifest, "runtime_tree_sha256", False),
        "manifest.runtime_tree_global_b": (ab_manifest, "runtime_tree_sha256", False),
        "manifest.runtime_tree_pre_b": (ab_manifest, "runtime_tree_sha256", False),
        "release.realpath": (os.path, "realpath", False),
        "runner.collect_findings_projection": (ab_runner, "_collect_findings", False),
        "runner.required_output_paths": (ab_runner, "_required_output_paths", False),
        "runner.final_result": (ab_runner, "_final_result", False),
        "runner.final_result_fallback": (ab_runner, "_reduce_events", False),
        "runner.round_results_projection": (ab_runner, "_project_round_results", False),
        "runner.result_object_projection": (ab_runner, "AbRunResult", False),
        "runner.round_projection": (ab_runner, "_compare_round", True),
        "runner.report_backfill": (ab_runner, "_backfill_interrupts", False),
    }
    module, name, after = point_map[point]
    if point == "release.realpath":
        # 只命中 T6 對 daemon 路徑的正規化；suite helper 自己的 CLI realpath 不算此格。
        target_path = os.fspath(env.side(side_label or "B").daemon_exe)
        original_realpath = os.path.realpath
        original_release_paths = suites.release_match_paths
        target_round_seen = {"value": False}

        def count_target_release_paths(manifest, side):
            result = original_release_paths(manifest, side)
            context = ab_runner._current_event_context()
            if (side.label == (side_label or "B") and context is not None
                    and context[0] == (round_number or 1)):
                target_round_seen["value"] = True
            return result

        def fail_t6_realpath(path, *args, **kwargs):
            if (target_round_seen["value"] and os.fspath(path) == target_path
                    and not state["injected"]):
                state["injected"] = True
                state["calls"] += 1
                state["recorded_calls_at_injection"] = len(env.recorded())
                raise exception
            return original_realpath(path, *args, **kwargs)

        monkeypatch.setattr(suites, "release_match_paths", count_target_release_paths)
        monkeypatch.setattr(os.path, "realpath", fail_t6_realpath)
        return state
    patch(module, name, after=after)
    return state


def _expected_exception_matrix_result(point, exception_kind, verified_product_fail):
    """§8.2 的單一事件金標；逐接點明列候選與其後真實衍生結果。"""
    general_reasons = {
        "context.copy": "HARNESS_SUITE_INFRA_ERROR",
        "harness.identity": "HARNESS_RELEASE_UNCONFIRMED",
        "release.boot_ticks": "HARNESS_RELEASE_UNCONFIRMED",
        "runner.tool_revision": "HARNESS_SUITE_INFRA_ERROR",
        "manifest.verify_frozen": "HARNESS_MANIFEST_DRIFT",
        "manifest.verify_frozen_global": "HARNESS_MANIFEST_DRIFT",
        "manifest.verify_frozen_a": "HARNESS_MANIFEST_DRIFT",
        "manifest.bundle_tree_global": "HARNESS_MANIFEST_DRIFT",
        "manifest.bundle_tree_pre_b": "HARNESS_MANIFEST_DRIFT",
        "manifest.bundle_tree_post_release": "HARNESS_MANIFEST_DRIFT",
        "manifest.runtime_tree_post_release": "HARNESS_MANIFEST_DRIFT",
        "release.default_probe": "HARNESS_SUITE_INFRA_ERROR",
        "dut.fresh_instance": "HARNESS_DUT_NOT_CLEAN",
        "dut.verify_clean": "HARNESS_DUT_NOT_CLEAN",
        "suites.run_side": "HARNESS_SUITE_INFRA_ERROR",
        "suites.verify_run_identity": "HARNESS_ARTIFACT_MISMATCH",
        "suites.release_match_paths": "HARNESS_RELEASE_UNCONFIRMED",
        "release.snapshot_from_endpoints": "HARNESS_RELEASE_UNCONFIRMED",
        "release.verify_released": "HARNESS_RELEASE_UNCONFIRMED",
        "dut.cleanup_instance": "HARNESS_RELEASE_UNCONFIRMED",
        "manifest.required_cases": "HARNESS_COMPARATOR_ERROR",
        "verdict.load_registered_changes": "HARNESS_COMPARATOR_ERROR",
        "verdict.case_changes": "HARNESS_COMPARATOR_ERROR",
        "diff.collect_side_findings": "HARNESS_COMPARATOR_ERROR",
        "diff.diff_l15": "HARNESS_COMPARATOR_ERROR",
        "verdict.collect_product_failures": "HARNESS_COMPARATOR_ERROR",
        "verdict.combine": "HARNESS_COMPARATOR_ERROR",
        "runner.run_side_call": "HARNESS_SUITE_INFRA_ERROR",
        "inventory.output_files": "HARNESS_SUITE_INFRA_ERROR",
        "report.build": "HARNESS_SUITE_INFRA_ERROR",
        "report.dumps": "HARNESS_SUITE_INFRA_ERROR",
        "report.atomic_write": "HARNESS_SUITE_INFRA_ERROR",
        "runner.timestamp_side_end": "HARNESS_SUITE_INFRA_ERROR",
    }
    run_only = {
        "context.copy", "diff.collect_side_findings", "inventory.output_files",
        "report.build", "report.dumps", "report.atomic_write",
    }
    release_followup = {
        "dut.verify_clean", "suites.run_side", "suites.release_match_paths",
        "release.snapshot_from_endpoints", "release.verify_released", "dut.cleanup_instance",
    }
    tree_followup = {"manifest.bundle_tree_post_release", "manifest.runtime_tree_post_release"}
    if verified_product_fail:
        if exception_kind == "runtime-error":
            if point in run_only:
                return "FAIL", None
            return "FAIL", general_reasons[point]
        if point == "diff.collect_side_findings":
            return "FAIL", "HARNESS_ABORTED" if exception_kind == "keyboard-interrupt" else "HARNESS_SUITE_INFRA_ERROR"
        if point in run_only:
            return "FAIL", None
        return "FAIL", "HARNESS_ABORTED" if exception_kind == "keyboard-interrupt" else "HARNESS_SUITE_INFRA_ERROR"

    if exception_kind == "runtime-error":
        return "INFRA_ERROR", general_reasons[point]
    if point in tree_followup:
        return "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT" if exception_kind == "keyboard-interrupt" else "HARNESS_SUITE_INFRA_ERROR"
    if point in release_followup:
        if exception_kind == "system-exit" and point in {"dut.verify_clean", "suites.run_side"}:
            return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"
        return "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED"
    if point in {"context.copy", "inventory.output_files"}:
        return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"
    return ("ABORTED", "HARNESS_ABORTED") if exception_kind == "keyboard-interrupt" else (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"
    )


# ---- 差分：手寫接點規則 × 前置狀態（R10-06 擴充） ----------------------------------------------

# R10-04：所有差分格注入的例外都帶絕對路徑與假密碼（str() 與 args 都含）；整份報告不得出現這些字。
_SECRET_PATH = "/r10-private-root/operator/.ssh/id_ed25519"
_SECRET_TOKEN = "--password=r10-hunter2-secret"
_SECRET_MESSAGE = f"open {_SECRET_PATH} failed: helper {_SECRET_TOKEN}"
_SECRET_MARKERS = (_SECRET_PATH, _SECRET_TOKEN, "r10-hunter2", "r10-private-root")


def _assert_report_has_no_exception_text(text):
    """2026-12-03 裁決：報告任何欄位（notes、detail、events、側別／輪欄位）都不得含完整例外字串。"""
    leaked = [marker for marker in _SECRET_MARKERS if marker in text]
    assert not leaked, f"報告含例外文字：{leaked!r}"


def _diff_rule(rule_id, inject, point, reason, stop, use, source, *, phase, round=None, side=None,
               attempt=1, sides=(), derived=(), prestates=None, missing_endpoints=False,
               harness_reason=False, probe_none=False, mode="dependency", precondition=None):
    """一列手寫規則。

    - ``phase``：故障在時間軸上的位置（global／side_pre／side_collect／side_post／compare:<位置>／finish）；
      前置狀態的事件依此決定出現在故障之前或之後。
    - ``mode``：dependency 以 ``_inject_exception_at`` 的座標注入依賴；observation／entry／emit 是 T6
      自有運算的故障（依賴已回傳後的觀測、進入依賴邊界之前、候選入冊），``inject`` 為產品接點名。
    - ``precondition``：雙事件格的前一個故障（fallback、第 2 次嘗試必須先有第 1 次失敗才可達）。
    """
    return {
        "id": rule_id, "inject": inject, "point": point, "reason": reason,
        "stop": stop, "use": use, "source": source, "phase": phase, "round": round, "side": side,
        "attempt": attempt, "sides": sides, "derived": derived, "prestates": prestates,
        "missing_endpoints": missing_endpoints, "harness_reason": harness_reason,
        "probe_none": probe_none, "mode": mode, "precondition": precondition,
    }


def _pre(inject, kind, point, reason, stop, use, *, attempt=1, round=None, side=None):
    return {"inject": inject, "kind": kind, "point": point, "reason": reason, "stop": stop,
            "use": use, "attempt": attempt, "round": round, "side": side}


_SIDE_AB = ("A", "B")
_FINISH_OWNED = ("side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort")

# 測試側的手寫接點→事件表。reason_use 是 §4.1／§4.2 的類別；不讀產品表或 reducer。
# 每一列的 source 欄直接對應設計稿 §3 的接點列；T6 自有接點（觀測、進入邊界前、入冊、修補）也明列。
_DIFFERENTIAL_SINGLE_RULES = (
    # §3.2 前置（無側別；全部 block_sides，故障後不啟動任何側別，前置狀態只有 N）
    _diff_rule("run-start-time", "runner.timestamp_run_start", "run.started_at",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only", "§3.2 run 開始時間 G/K/S",
               phase="global"),
    *(
        _diff_rule(f"run-start-time-fallback{suffix}", "runner.timestamp_run_start_fallback",
                   "run.started_at_fallback", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only",
                   f"§3.2 run 開始時間 fallback（前置：開始時間 {tag}；R11-04(d)）", phase="global",
                   precondition=_pre("runner.timestamp_run_start", kind, "run.started_at",
                                     "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only"))
        for suffix, tag, kind in (("", "G", "runtime-error"), ("-after-k", "K", "keyboard-interrupt"),
                                  ("-after-s", "S", "system-exit"))
    ),
    _diff_rule("context-copy", "context.copy", "run.context_copy",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only", "§3.2 context 複本 G/K/S",
               phase="global", derived=("missing_context",)),
    _diff_rule("harness-identity", "harness.identity", "run.harness_identity",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only", "§3.2 身分接點 G/K/S",
               phase="global"),
    _diff_rule("harness-identity-projection", "harness.identity_projection", "run.identity_projection",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only", "§3.2 身分投影 G/K/S",
               phase="global"),
    _diff_rule("boot-ticks", "release.boot_ticks", "run.boot_ticks",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only", "§3.2 boot_ticks G/K/S",
               phase="global"),
    _diff_rule("tool-revision", "runner.tool_revision", "run.tool_revision",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only", "§3.2 git revision G/K/S",
               phase="global"),
    _diff_rule("global-frozen", "manifest.verify_frozen_global", "run.verify_frozen",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only", "§3.2 全域 frozen G/K/S",
               phase="global"),
    _diff_rule("run-unhandled", "run.verify_frozen", "run.unhandled",
               "HARNESS_SUITE_INFRA_ERROR", "stop_run", "run_only",
               "§5 主流程總捕捉：全域 frozen 回傳後 T6 觀測失敗", phase="global", mode="observation"),
    _diff_rule("global-bundle-tree-a", "manifest.bundle_tree_global", "run.bundle_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only", "§3.2 全域 A bundle tree G/K/S",
               phase="global", attempt=1),
    _diff_rule("global-bundle-tree-b", "manifest.bundle_tree_global_b", "run.bundle_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only", "§3.2 全域 B bundle tree G/K/S",
               phase="global", attempt=2),
    _diff_rule("global-runtime-tree-a", "manifest.runtime_tree_global", "run.runtime_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only", "§3.2 全域 A runtime tree G/K/S",
               phase="global", attempt=1),
    _diff_rule("global-runtime-tree-b", "manifest.runtime_tree_global_b", "run.runtime_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only", "§3.2 全域 B runtime tree G/K/S",
               phase="global", attempt=2),
    _diff_rule("default-probe", "release.default_probe", "run.default_probe",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only", "§3.2 default probe G/K/S",
               phase="global", probe_none=True),
    # §3.3 每側：收集之前（block_sides；B 的 FAIL 尚未建立，只有 verify-identity 的 B 有「FAIL 檔存在但未驗證」）
    _diff_rule("side-start-time", "runner.timestamp_side_start", "side.started_at",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", "§3.3 側別開始時間 G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB),
    _diff_rule("side-frozen", "manifest.verify_frozen", "side.verify_frozen",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "round_abort", "§3.3 側別 frozen G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB),
    _diff_rule("side-pre-bundle-tree", "manifest.bundle_tree_pre_b", "side.pre_bundle_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "round_abort", "§3.3 側前 bundle tree G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB),
    _diff_rule("side-pre-runtime-tree", "manifest.runtime_tree_pre_b", "side.pre_runtime_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "round_abort", "§3.3 側前 runtime tree G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB),
    _diff_rule("fresh-instance", "dut.fresh_instance", "side.fresh_instance",
               "HARNESS_DUT_NOT_CLEAN", "block_sides", "round_abort", "§3.3 fresh_instance G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB, harness_reason=True),
    _diff_rule("fresh-instance-observation", "side.fresh_instance", "runner.run_side_call",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
               "§3.3 fresh_instance 正常列＋發布觀測列（R10-02：所有權先於觀測）", phase="side_pre",
               round=1, sides=_SIDE_AB, mode="observation", derived=("release_value",),
               missing_endpoints=True),
    _diff_rule("verify-clean", "dut.verify_clean", "side.verify_clean",
               "HARNESS_DUT_NOT_CLEAN", "block_sides", "round_abort", "§3.3 verify_clean G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB, harness_reason=True,
               derived=("release_value",), missing_endpoints=True),
    _diff_rule("suite-entry", "suites.run_side", "side.suite",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", "§3.3 suites.run_side G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB, harness_reason=True,
               derived=("release_value",), missing_endpoints=True),
    _diff_rule("verify-identity", "suites.verify_run_identity", "side.verify_identity",
               "HARNESS_ARTIFACT_MISMATCH", "block_sides", "round_abort", "§3.3 identity G/K/S",
               phase="side_pre", round=1, sides=_SIDE_AB, prestates={"A": ("N",), "B": ("N", "F", "Sa")}),
    # §3.3 單側收集（一般例外 stop=none、run_only；K/S 仍允許剩餘一次純讀取）
    _diff_rule("collect-findings-attempt-1", "diff.collect_side_findings", "side.collect_findings",
               "HARNESS_COMPARATOR_ERROR", "none", "run_only", "§3.3 collect attempt 1 G/K/S",
               phase="side_collect", round=1, sides=_SIDE_AB, attempt=1),
    _diff_rule("collect-findings-attempt-2-after-g", "diff.collect_side_findings", "side.collect_findings",
               "HARNESS_COMPARATOR_ERROR", "none", "run_only",
               "§3.3 collect attempt 2 G/K/S（前置：attempt 1 G）", phase="side_collect", round=1,
               sides=_SIDE_AB, attempt=2,
               precondition=_pre("diff.collect_side_findings", "runtime-error", "side.collect_findings",
                                 "HARNESS_COMPARATOR_ERROR", "none", "run_only", attempt=1, round=1)),
    _diff_rule("collect-findings-attempt-2-after-k", "diff.collect_side_findings", "side.collect_findings",
               "HARNESS_COMPARATOR_ERROR", "none", "run_only",
               "§3.3 collect attempt 2 G/K/S（前置：attempt 1 K，剩餘一次純讀取）", phase="side_collect",
               round=1, sides=_SIDE_AB, attempt=2, prestates={"A": ("N",), "B": ("N", "F")},
               precondition=_pre("diff.collect_side_findings", "keyboard-interrupt", "side.collect_findings",
                                 "HARNESS_COMPARATOR_ERROR", "none", "run_only", attempt=1, round=1)),
    _diff_rule("collect-findings-projection", "runner.collect_findings_projection",
               "side.collect_findings_projection", "HARNESS_COMPARATOR_ERROR", "none", "run_only",
               "§3.3 T6 findings projection G/K/S", phase="side_collect", round=1, sides=_SIDE_AB),
    # §3.4 當側釋放與清理（每步各自保護；A 用已驗證安全 FAIL「Sa」、B 用已成立產品 FAIL「F」作 FAIL 前置）
    _diff_rule("release-realpath", "release.realpath", "side.release_match_paths",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort",
               "§3.4 release_match_paths/realpath G/K/S", phase="side_post", round=1, sides=_SIDE_AB,
               derived=("release_error",)),
    _diff_rule("release-snapshot", "release.snapshot_from_endpoints", "side.snapshot",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort",
               "§3.4 snapshot G/K/S", phase="side_post", round=1, sides=_SIDE_AB, derived=("release_error",)),
    _diff_rule("release-verifier", "release.verify_released", "side.verify_released",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort",
               "§3.4 verify_released G/K/S", phase="side_post", round=1, sides=_SIDE_AB,
               derived=("release_error",)),
    _diff_rule("cleanup", "dut.cleanup_instance", "side.cleanup",
               "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort",
               "§3.4 cleanup G/K/S", phase="side_post", round=1, sides=_SIDE_AB, derived=("cleanup_error",)),
    _diff_rule("post-bundle-tree", "manifest.bundle_tree_post_release", "side.post_bundle_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "round_abort",
               "§3.4 post bundle tree G/K/S", phase="side_post", round=1, sides=_SIDE_AB, derived=("tree_error",)),
    _diff_rule("post-runtime-tree", "manifest.runtime_tree_post_release", "side.post_runtime_tree",
               "HARNESS_MANIFEST_DRIFT", "block_sides", "round_abort",
               "§3.4 post runtime tree G/K/S", phase="side_post", round=1, sides=_SIDE_AB, derived=("tree_error",)),
    # §3.4 T6 自有收尾運算（R10-02）：進入外部呼叫前被打斷 → 入冊後補做；已回傳後觀測被打斷 → 不重做
    *(
        _diff_rule(f"{name}-entry", target, *_FINISH_OWNED,
                   f"§3.4／§5 {target} 進入依賴邊界前 T6 中斷（R10-02 已嘗試旗標）", phase="side_post",
                   round=1, sides=_SIDE_AB, mode="entry")
        for name, target in (
            ("release-paths", "side.release_match_paths"), ("snapshot", "side.snapshot"),
            ("verifier", "side.verify_released"), ("cleanup", "side.cleanup"),
            ("post-bundle", "side.post_bundle_tree"), ("post-runtime", "side.post_runtime_tree"),
        )
    ),
    *(
        _diff_rule(f"{name}-observation", target, *_FINISH_OWNED,
                   f"§3.4／§5 {target} 已回傳後 T6 觀測中斷（結果已保存，不重做外部呼叫）",
                   phase="side_post", round=1, sides=_SIDE_AB, mode="observation")
        for name, target in (
            ("release-paths", "side.release_match_paths"), ("snapshot", "side.snapshot"),
            ("verifier", "side.verify_released"), ("release-result", "side.release_result"),
            ("cleanup", "side.cleanup"), ("post-bundle", "side.post_bundle_tree"),
            ("post-runtime", "side.post_runtime_tree"),
        )
    ),
    _diff_rule("side-finish-time", "runner.timestamp_side_end", "side.finished_at",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
               "§3.3 側別結束時間 G/K/S", phase="side_post", round=1, sides=_SIDE_AB),
    _diff_rule("side-return-boundary", "runner.run_side_call", "runner.run_side_call",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
               "§3.3 _run_side 回傳邊界 G/K/S", phase="side_post", round=1, sides=_SIDE_AB),
    # §3.5 比較區（N／F／Fa＝A 來源跨側差異／Sd＝只在 diff 出現的 B 安全來源）
    _diff_rule("compare-required", "manifest.required_cases", "round.required_cases",
               "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", "§3.5 required_cases G/K/S",
               phase="compare:required", round=1),
    _diff_rule("compare-registered", "verdict.load_registered_changes", "round.load_registered",
               "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", "§3.5 load_registered G/K/S",
               phase="compare:registered", round=1),
    _diff_rule("compare-case-changes", "verdict.case_changes", "round.case_changes",
               "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", "§3.5 case_changes G/K/S",
               phase="compare:case_changes", round=1),
    _diff_rule("compare-diff", "diff.diff_l15", "round.diff_l15",
               "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", "§3.5 diff_l15 G/K/S",
               phase="compare:diff", round=1),
    _diff_rule("compare-product-failures", "verdict.collect_product_failures",
               "round.collect_product_failures", "HARNESS_COMPARATOR_ERROR", "none",
               "round_comparator", "§3.5 collect_product_failures G/K/S", phase="compare:products", round=1),
    _diff_rule("compare-combine", "verdict.combine", "round.combine",
               "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", "§3.5 combine G/K/S",
               phase="compare:combine", round=1),
    _diff_rule("round-projection", "runner.round_projection", "round.projection",
               "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only",
               "§3.5 T6 輪投影 G/K/S", phase="compare:projection", round=1),
    # §3.5 run 收尾（N／F；fallback 與第 2 次以前一個故障為前置）
    _diff_rule("required-output-paths", "runner.required_output_paths", "run.output_inventory",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 required output projection G/K/S",
               phase="finish", derived=("inventory_error",)),
    _diff_rule("output-inventory", "inventory.output_files", "run.output_inventory",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 output inventory G/K/S",
               phase="finish", derived=("inventory_error",)),
    _diff_rule("run-finish-time", "runner.timestamp_run_end", "run.finished_at",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 run 結束時間 G/K/S", phase="finish"),
    *(
        _diff_rule(f"run-finish-time-fallback-after-{tag}", "runner.timestamp_run_end_fallback",
                   "run.finished_at_fallback", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only",
                   f"§3.5 run 結束時間 fallback G/K/S（前置：結束時間 {tag.upper()}）", phase="finish",
                   precondition=_pre("runner.timestamp_run_end", kind, "run.finished_at",
                                     "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"))
        for tag, kind in (("g", "runtime-error"), ("k", "keyboard-interrupt"))
    ),
    _diff_rule("final-result-projection", "runner.final_result", "run.result_reduce",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 final result G/K/S", phase="finish"),
    *(
        _diff_rule(f"final-result-fallback-after-{tag}", "runner.final_result_fallback",
                   "run.result_reduce_fallback", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only",
                   f"§3.5 result reducer fallback G/K/S（前置：主投影 {tag.upper()}；本次報告失敗後第 2 次重建）",
                   phase="finish",
                   precondition=_pre("runner.final_result", kind, "run.result_reduce",
                                     "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"))
        for tag, kind in (("g", "runtime-error"), ("k", "keyboard-interrupt"))
    ),
    # §5 共同出口的 T6 自有運算（R10 稽核 2.2 第 148、149 列）：依賴回傳後觀測失敗、進入邊界前被打斷
    *(
        _diff_rule(f"common-exit-{name}-{mode}", target, "run.common_exit", "HARNESS_SUITE_INFRA_ERROR", "none",
                   "run_only", f"§5 共同出口 {target} {mode} 故障（入冊後續行，不跳過列冊與報告）",
                   phase="finish", mode=mode, derived=derived)
        for name, target, mode, derived in (
            ("round-results", "run.round_results_projection", "observation", ()),
            ("inventory", "run.output_inventory", "observation", ()),
            ("inventory", "run.output_inventory", "entry", ("inventory_not_attempted",)),
            ("finish-time", "run.finished_at", "observation", ()),
        )
    ),
    _diff_rule("round-results-projection", "runner.round_results_projection",
               "run.round_results_projection", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only",
               "§3.5 RoundResult projection G/K/S", phase="finish"),
    _diff_rule("result-object-projection", "runner.result_object_projection", "run.result_projection",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 AbRunResult projection G/K/S",
               phase="finish"),
    _diff_rule("report-backfill", "runner.report_backfill", "run.report_backfill",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only",
               "§3.8 報告嘗試前的補記 G/K/S（R12-02：消耗本次嘗試）", phase="finish"),
    _diff_rule("report-build", "report.build", "run.report_build",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 report build G/K/S", phase="finish"),
    _diff_rule("report-dumps", "report.dumps", "run.report_dumps",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 report dumps G/K/S", phase="finish"),
    _diff_rule("report-write", "report.atomic_write", "run.report_atomic_write",
               "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", "§3.5 atomic write G/K/S", phase="finish"),
)

# 前置狀態依可達性展開；不可達者的理由（R10-06）：
# - global：所有前置故障都 block_sides 或 stop_run，故障後不啟動側別，FAIL 不可能建立。
# - side_pre：B 的 FAIL 只在 B 收集時建立，收集前的故障（block_sides／stop_run）之後不會再收集為已驗證；
#   verify-identity 的 B 另列 F 格（suite 已寫出 FAIL 檔，但身分未驗證只能進 unverified）。
#   B 側前另列 Sa：A 在 B 之前已以真實 invariant 檔成立安全 FAIL，B 的側前故障決定同輪 FAIL reason
#   （R11-04(b)：reason_use 可觀察）。A 側前在第一輪之前沒有任何 FAIL，改由
#   test_second_round_a_side_preflight_after_established_b_fail（第二輪 B 已成立 FAIL 後的 A）覆蓋。
# - side_collect：B 側用 F；A 側用 F（一般例外後 B 照跑並建立 FAIL，K/S 則 B 不啟動，F 不改結果）。
# - side_post：B 用 F；A 用 Sa（A 收尾故障一律 block_sides／stop_run，B 不會啟動，只有 A 自己的安全 FAIL 可達）。
# - compare：N／F／Fa／Sd 都可達；finish：N／F（run 收尾的 reason_use 為 run_only，與 FAIL 前置無交互）。
_PRESTATES_BY_PHASE = {
    "global": ("N",),
    "side_collect": ("N", "F"),
    "finish": ("N", "F"),
}


def _rule_prestates(rule, side):
    if rule["prestates"] is not None:
        return rule["prestates"].get(side, ("N",))
    phase = rule["phase"]
    if phase.startswith("compare:"):
        return ("N", "F", "Fa", "Sd")
    if phase == "side_post":
        return ("N", "F") if side == "B" else ("N", "Sa")
    if phase == "side_pre":
        return ("N", "Sa") if side == "B" else ("N",)
    return _PRESTATES_BY_PHASE[phase]


def _differential_rule_cases():
    cases = []
    for rule in _DIFFERENTIAL_SINGLE_RULES:
        for side in (rule["sides"] or (rule["side"],)):
            for prestate in _rule_prestates(rule, side):
                cases.append({**rule, "side": side, "prestate": prestate, "base_id": rule["id"],
                              "id": f"{rule['id']}-{side or 'run'}-{prestate}"})
    return cases


def _differential_exception(kind):
    if kind == "runtime-error":
        return RuntimeError(_SECRET_MESSAGE, _SECRET_PATH), "RuntimeError"
    if kind == "keyboard-interrupt":
        return KeyboardInterrupt(_SECRET_MESSAGE, _SECRET_PATH), "KeyboardInterrupt"
    if kind == "system-exit":
        # 字串 code：不得出現在 exit_code 或報告任何欄位（R10-04）。
        return SystemExit(_SECRET_MESSAGE), "SystemExit"
    raise AssertionError(kind)


_TYPE_NAMES = {"runtime-error": "RuntimeError", "keyboard-interrupt": "KeyboardInterrupt",
               "system-exit": "SystemExit"}
_COMPARE_POSITIONS = ("required", "registered", "case_changes", "diff", "products", "combine", "projection")


def _rule_preconditions(rule):
    """回傳手寫故障格前置注入；primary K 重試兩次後，run finish fallback 才可達。"""
    precondition = rule["precondition"]
    if precondition is None:
        return ()
    if rule["base_id"] == "run-finish-time-fallback-after-k":
        return precondition, {**precondition, "attempt": 2}
    return (precondition,)


def _fault_fields(kind, reason, stop, use, round):
    """§3.1 E1／E2／E3 的手寫對應：K、S 不看接點；G 依接點列。"""
    if kind == "runtime-error":
        return "INFRA_ERROR", reason, stop, use
    abort_use = "round_abort" if round is not None else use
    if kind == "keyboard-interrupt":
        return "ABORTED", "HARNESS_ABORTED", "stop_run", abort_use
    return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run", abort_use


def _rule_expected_candidates(rule, kind, *, prestate="N", failure_sources=()):
    """依表列 §3 規則與前置狀態組成完整候選序列；expected_decision 再套 §4 演算法。"""
    rows = []
    side = rule["side"]
    phase = rule["phase"]

    def emit(point, verdict, reason, *, round=None, side=None, stop="none", use="run_only",
             kind="value", attempt=1, cause_seq=None, exception_type=None):
        rows.append(_oracle_event(len(rows) + 1, verdict, reason, round=round, side=side, use=use,
                                  stop=stop, point=point, kind=kind, attempt=attempt,
                                  cause_seq=cause_seq, exception_type=exception_type))
        return len(rows)

    b_findings = {"recorded": False}

    def a_side_events():
        if prestate == "Sa":
            emit("side.collect_findings", "FAIL", None, round=1, side="A", use="finding", kind="finding")

    def b_side_events(*, collected=True):
        if prestate == "F" and collected:
            for _source in failure_sources:
                emit("side.collect_findings", "FAIL", None, round=1, side="B", use="finding", kind="finding")
            b_findings["recorded"] = True
        if prestate == "Sd":
            for attempt in (1, 2):
                emit("side.collect_findings", "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="B",
                     kind="exception", attempt=attempt, exception_type="RuntimeError")

    def compare_events(until):
        position = _COMPARE_POSITIONS.index(until)
        if prestate == "Sd" and position > _COMPARE_POSITIONS.index("diff"):
            emit("round.diff_l15", "FAIL", None, round=1, side="B", use="finding", kind="finding")
        if position > _COMPARE_POSITIONS.index("products"):
            if prestate == "Fa":
                emit("round.collect_product_failures", "FAIL", None, round=1, side="A",
                     use="finding", kind="finding")
            if prestate == "F" and not b_findings["recorded"]:
                # B 單側收集沒有成功時，同一批來源由 T7 的 diff.product_failures 在比較區保全。
                for _source in failure_sources:
                    emit("round.collect_product_failures", "FAIL", None, round=1, side="B",
                         use="finding", kind="finding")
        if position > _COMPARE_POSITIONS.index("combine"):
            emit("round.combine", "PASS" if prestate == "N" else "FAIL", None, round=1,
                 use="round_combine", kind="decision")

    def fault_events():
        stops = []
        for precondition in _rule_preconditions(rule):
            verdict, reason, stop, use = _fault_fields(
                precondition["kind"], precondition["reason"], precondition["stop"], precondition["use"],
                precondition["round"])
            emit(precondition["point"], verdict, reason, round=precondition["round"],
                 side=side if precondition["round"] is not None else None, stop=stop, use=use,
                 kind="exception", attempt=precondition["attempt"],
                 exception_type=_TYPE_NAMES[precondition["kind"]])
            stops.append(stop)
        verdict, reason, stop, use = _fault_fields(kind, rule["reason"], rule["stop"], rule["use"], rule["round"])
        fault_seq = emit(rule["point"], verdict, reason, round=rule["round"], side=side, stop=stop, use=use,
                         kind="exception", attempt=rule["attempt"], exception_type=_TYPE_NAMES[kind])
        stops.append(stop)
        retry_succeeds = kind in {"keyboard-interrupt", "system-exit"} and rule["point"] in {
            "run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup",
        }
        for derived in rule["derived"]:
            if retry_succeeds and derived in {"cleanup_error", "inventory_error"}:
                continue
            if derived == "release_value":
                emit("side.release_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side=side,
                     stop="block_sides", use="round_abort", kind="value")
            elif derived == "release_error":
                emit("side.release_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side=side,
                     stop="block_sides", use="round_abort", kind="derived", cause_seq=fault_seq)
            elif derived == "cleanup_error":
                emit("side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side=side,
                     stop="block_sides", use="round_abort", kind="derived", cause_seq=fault_seq)
            elif derived == "tree_error" and kind != "runtime-error":
                emit(f"{rule['point']}_unverified", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", round=1,
                     side=side, stop="block_sides", use="round_abort", kind="derived", cause_seq=fault_seq)
            elif derived == "inventory_error" and kind != "runtime-error":
                emit("run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                     kind="derived", cause_seq=fault_seq)
            elif derived == "inventory_not_attempted":
                # 外層 guard 的 K/S 會依返回語意補做；僅此四格不再有 incomplete 衍生事件。
                if not (rule["id"] in {"common-exit-inventory-entry-run-N", "common-exit-inventory-entry-run-F"}
                        and kind in {"keyboard-interrupt", "system-exit"}):
                    emit("run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                         kind="derived", cause_seq=fault_seq)
            elif derived == "missing_context":
                emit("run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
        if rule["missing_endpoints"]:
            emit("run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
        return "stop_run" if "stop_run" in stops else "block_sides" if "block_sides" in stops else "none"

    if phase == "global":
        fault_events()
    elif phase == "side_pre":
        if side == "B":
            a_side_events()
        fault_events()
    elif phase == "side_collect":
        if side == "B":
            a_side_events()
        overall = fault_events()
        own_collected = not _rule_preconditions(rule) and rule["inject"] != "runner.collect_findings_projection"
        if side == "B" and own_collected:
            b_side_events()
        if overall == "none":
            if side == "A":
                b_side_events()
            compare_events("projection")
    elif phase == "side_post":
        a_side_events()
        if side == "B":
            b_side_events()
        fault_events()
    elif phase.startswith("compare:"):
        a_side_events()
        b_side_events()
        compare_events(phase.partition(":")[2])
        fault_events()
    elif phase == "finish":
        a_side_events()
        b_side_events()
        compare_events("projection")
        fault_events()
    else:
        raise AssertionError(phase)
    return rows


def _write_run_hook(env, mutate):
    """包住 FunctestFake 寫 run 目錄的步驟：用真實檔案改寫，不替換 parser 或 T7。"""
    original = env.functest._write_run

    def write_run(report_dir, run_case_id, run_index, *, side, round_, verdict, behavior, parsed, env, context):
        run_dir = original(report_dir, run_case_id, run_index, side=side, round_=round_, verdict=verdict,
                           behavior=behavior, parsed=parsed, env=env, context=context)
        mutate(run_dir, run_case_id, side, round_)
        return run_dir

    env.functest._write_run = write_run


def _add_extra_cli_call(env, *, side_label, case_id, round_number=1):
    """在指定側、案例的真實 cli.ndjson 多加一筆有效呼叫並更新 manifest 雜湊（T7 判為該側來源差異）。"""
    def mutate(run_dir, run_case_id, side, round_):
        if side != side_label or run_case_id != case_id or round_ != round_number:
            return
        cli_path = run_dir / "cli.ndjson"
        lines = cli_path.read_bytes().splitlines(keepends=True)
        cli_path.write_bytes(b"".join(lines) + lines[-1])
        manifest_path = run_dir / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["evidence"]["cli_log"]["sha256"] = hashlib.sha256(cli_path.read_bytes()).hexdigest()
        manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")

    _write_run_hook(env, mutate)


def _prestate_env(tmp_path, monkeypatch, prestate, **kwargs):
    """前置狀態一律以真實 func-test 檔案、真實 parser 與真實 T7 建立。

    - N：無 FAIL；F：B 第 1 輪一個逐案 FAIL（單側收集即成立）；
    - Fa：A 一個案例多一筆有效 CLI 呼叫，只有 T7 跨側差異（source_refs.b 為 None）判 FAIL；
    - Sd：B 的真實 comparison.json 含 invariant FAIL，且 B 單側收集兩次一般例外，只能由 diff 保全；
    - Sa：A 的真實 comparison.json 含 invariant FAIL（A 側已驗證安全 FAIL）。
    """
    env = _env(tmp_path, b_product_fail_rounds=(1,) if prestate == "F" else (), **kwargs)
    case_id = env.m.case_ids[0]
    if prestate == "Fa":
        _add_extra_cli_call(env, side_label="A", case_id=case_id)
    elif prestate == "Sd":
        env.functest.set(case_id, side="B", invariants=(("zero_tx_on_reject", "FAIL"),))
        for attempt in (1, 2):
            _inject_exception_at(monkeypatch, env, "diff.collect_side_findings",
                                 RuntimeError(_SECRET_MESSAGE, _SECRET_PATH),
                                 round_number=1, side_label="B", attempt_number=attempt)
    elif prestate == "Sa":
        env.functest.set(case_id, side="A", invariants=(("zero_tx_on_reject", "FAIL"),))
    elif prestate not in {"N", "F"}:
        raise AssertionError(prestate)
    return env


def _inject_t6_fault(monkeypatch, mode, point, exception, *, round_number=None, side_label=None):
    """T6 自有運算的確定性故障：observation（依賴回傳後的觀測）、entry（進入依賴邊界前）、emit（候選入冊）。"""
    state = {"injected": False}

    def matches(event_point, kwargs):
        return (event_point == point and not state["injected"]
                and kwargs.get("round") == round_number and kwargs.get("side") == side_label)

    if mode == "observation":
        original = ab_runner._emit_observation

        def observation(run_state, event_point, **kwargs):
            if matches(event_point, kwargs):
                state["injected"] = True
                raise exception
            return original(run_state, event_point, **kwargs)

        monkeypatch.setattr(ab_runner, "_emit_observation", observation)
    elif mode == "entry":
        original_call = ab_runner._call_dependency

        def call_dependency(run_state, event_point, function, *args, **kwargs):
            if matches(event_point, kwargs):
                state["injected"] = True
                raise exception
            return original_call(run_state, event_point, function, *args, **kwargs)

        monkeypatch.setattr(ab_runner, "_call_dependency", call_dependency)
    elif mode == "record":
        original_record = ab_runner._emit_exception

        def emit_exception(run_state, event_point, exc, **kwargs):
            if matches(event_point, kwargs):
                state["injected"] = True
                raise exception
            return original_record(run_state, event_point, exc, **kwargs)

        monkeypatch.setattr(ab_runner, "_emit_exception", emit_exception)
    elif mode == "emit_after":
        original_after = ab_runner._emit_candidate

        def emit_candidate_then_raise(run_state, event_point, *args, **kwargs):
            event = original_after(run_state, event_point, *args, **kwargs)
            if matches(event_point, kwargs):
                state["injected"] = True
                raise exception
            return event

        monkeypatch.setattr(ab_runner, "_emit_candidate", emit_candidate_then_raise)
    elif mode == "emit":
        original_emit = ab_runner._emit_candidate

        def emit_candidate(run_state, event_point, *args, **kwargs):
            if matches(event_point, kwargs):
                state["injected"] = True
                raise exception
            return original_emit(run_state, event_point, *args, **kwargs)

        monkeypatch.setattr(ab_runner, "_emit_candidate", emit_candidate)
    else:
        raise AssertionError(mode)
    return state


def _capture_run_state(monkeypatch):
    """取得 run_ab 內部的事件 journal；只供無報告出口重放與修補檢查，不影響產品流程。"""
    captured = {}
    original = ab_runner._RunState.create.__func__

    def create(cls):
        run_state = original(cls)
        captured["state"] = run_state
        return run_state

    monkeypatch.setattr(ab_runner._RunState, "create", classmethod(create))
    return captured


def _assert_owned_instances_finished(events, created, cleaned, *, lost_observation=None):
    """I9：每個已建立的實例都嘗試釋放與 cleanup；cleanup 僅在 K/S 後缺返回觀察時可到兩次。

    ``lost_observation`` 是本格注入「依賴已回傳後觀測失敗」的 (point, side, round)：該步外部呼叫
    已發生（cleanup spy 仍計一次），但成功觀測被故障取代，事件數為 0。
    """
    assert sorted(created) == sorted(set(created)), created
    assert set(cleaned) <= set(created), (created, cleaned)
    for label, round_number in created:
        def count(point):
            # 只數「該步的嘗試」：成功觀測或例外；同一接點名的值違規候選（如 tree 漂移）不算嘗試。
            return sum(1 for event in events if event["point"] == point
                       and event["kind"] in {"observation", "exception", "exception_backfill"}
                       and event["side"] == label and event["round"] == round_number)
        for point in ("side.release_match_paths", "side.cleanup", "side.post_bundle_tree",
                      "side.post_runtime_tree"):
            point_events = [event for event in events if event["point"] == point
                            and event["side"] == label and event["round"] == round_number
                            and event["kind"] in {"observation", "exception", "exception_backfill"}]
            expected = 0 if lost_observation == (point, label, round_number) else 1
            if point == "side.cleanup" and any(
                    event["attempt"] == 1 and event["kind"] in {"exception", "exception_backfill"}
                and event["exception_type"] in {"KeyboardInterrupt", "SystemExit"}
                for event in point_events
            ) and any(event["attempt"] == 2 for event in point_events):
                expected = 2
            assert count(point) == expected, (label, round_number, point, count(point), point_events)
            if point == "side.cleanup":
                expected_calls = 2 if expected == 2 else 1
                assert cleaned.count((label, round_number)) == expected_calls, (
                    label, round_number, "cleanup 呼叫次數", cleaned.count((label, round_number)),
                    expected_calls, point_events,
                )
        for point in ("side.snapshot", "side.verify_released"):
            assert count(point) <= 1, (label, round_number, point, count(point))


def _install_injection(monkeypatch, env, rule, inject, exception, *, attempt, round_number, side_label):
    mode = rule["mode"]
    if mode == "dependency":
        return _inject_exception_at(monkeypatch, env, inject, exception, round_number=round_number,
                                    side_label=side_label, attempt_number=attempt)
    return _inject_t6_fault(monkeypatch, mode, inject, exception, round_number=round_number,
                            side_label=side_label)


@pytest.mark.parametrize("rule", _differential_rule_cases(), ids=lambda value: value["id"])
@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_run_ab_events_match_handwritten_rule_oracle_for_single_faults(
    tmp_path, monkeypatch, rule, exception_kind,
):
    """逐一測手寫 §3 接點表的可達故障；規則列明接點、座標、前置狀態與 derived cause。

    選格規則（不抽樣、不依執行結果挑格）：
    - 接點：_DIFFERENTIAL_SINGLE_RULES 全列，含前置、每側（A、B 都測）、收集第 1／2 次、釋放／cleanup／tree、
      T6 自有收尾運算（進入依賴邊界前、依賴回傳後觀測）、比較鏈、輪投影、結果投影、fallback 與三個報告階段。
      fallback 與第 2 次嘗試必須先有前一個故障才可達，寫成明列前置條件的雙事件列（precondition 欄）。
    - 型別：每列 G／K／S 三種；H 另見 test_run_ab_events_match_handwritten_rule_oracle_for_harness_errors，
      V 另見 test_run_ab_value_violations_match_handwritten_rule_oracle。
    - 前置狀態：依 _rule_prestates 的可達性展開（理由見 _PRESTATES_BY_PHASE 上方註解）；比較區與 run 收尾
      的 F 前置一起展開，不限 side == "B"。FAIL 前置讓 reason_use 改變 FAIL reason（I5b），所以 reason_use
      錯置會在這些格變紅。
    - 每格比對：完整候選序列與 decision（獨立 oracle）、非一般例外重拋原物件、I9 收尾（每個實例 cleanup
      恰一次、每個外部收尾步驟至多一次）、整份報告不含注入例外的路徑與密碼（R10-04）。
    """
    env = _prestate_env(tmp_path, monkeypatch, rule["prestate"])
    captured = _capture_run_state(monkeypatch)
    injected, exception_type = _differential_exception(exception_kind)
    first_non_general = None
    precondition_states = []
    for precondition in _rule_preconditions(rule):
        pre_exception, _pre_type = _differential_exception(precondition["kind"])
        state = _inject_exception_at(monkeypatch, env, precondition["inject"], pre_exception,
                                     round_number=precondition["round"],
                                     side_label=rule["side"] if precondition["round"] is not None else None,
                                     attempt_number=precondition["attempt"])
        precondition_states.append(state)
        if first_non_general is None and not isinstance(pre_exception, Exception):
            first_non_general = pre_exception
    if first_non_general is None and not isinstance(injected, Exception):
        first_non_general = injected
    state = _install_injection(monkeypatch, env, rule, rule["inject"], injected, attempt=rule["attempt"],
                               round_number=rule["round"], side_label=rule["side"])
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    run = (lambda: _run_without_probe(tmp_path, env)) if rule["probe_none"] else (lambda: _run(tmp_path, env))

    if first_non_general is None:
        result = run()
    else:
        with pytest.raises(BaseException) as excinfo:
            run()
        assert excinfo.value is first_non_general
        result = None
    assert state["injected"], (rule["id"], state.get("target"))
    assert all(item["injected"] for item in precondition_states), (rule["id"], precondition_states)
    report_path = tmp_path / "out" / "ab-report.json"
    report_text = report_path.read_text(encoding="utf-8")
    report = json.loads(report_text)
    assert report["events"]
    assert result is None or (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])

    sources = env.failure_sources("B", 1) if rule["prestate"] == "F" else []
    if rule["prestate"] == "F" and (rule["side"] != "A" or first_non_general is None):
        # A 側 K/S 之後 B 不啟動，F 前置不會建立（同一列的 G 格會建立並驗證）。
        assert sources, rule["id"]
    expected_events = _rule_expected_candidates(
        rule, exception_kind, prestate=rule["prestate"], failure_sources=sources,
    )
    _assert_public_events_match_oracle(report, expected_events, (("A", "B"),))
    if (rule["id"] in {"common-exit-inventory-entry-run-N", "common-exit-inventory-entry-run-F"}
            and exception_kind in {"keyboard-interrupt", "system-exit"}):
        inventory_observations = [event for event in report["events"]
                                  if event["point"] == "run.output_inventory"
                                  and event["kind"] == "observation"]
        assert len(inventory_observations) == 1, inventory_observations
        assert inventory_observations[0]["attempt"] == 2, inventory_observations
        assert not any(event["point"] == "run.output_inventory_incomplete"
                       for event in report["events"])
    assert any(event["point"] == rule["point"]
               and event["exception_type"] == exception_type for event in report["events"])
    lost = ((rule["inject"], rule["side"], rule["round"]) if rule["mode"] == "observation" else None)
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned, lost_observation=lost)
    _assert_report_has_no_exception_text(report_text)


# ---- 差分：正常回傳的違規值（V）× 側別 × 前置狀態 --------------------------------------------------


def _value_at(monkeypatch, module, name, target, make_value):
    """在 (round, side, phase, attempt) 座標讓依賴正常回傳違規值；其他呼叫照原樣。"""
    original = getattr(module, name)
    state = {"injected": False}

    def wrapped(*args, **kwargs):
        if ab_runner._current_event_context() == target and not state["injected"]:
            state["injected"] = True
            return make_value(original, *args, **kwargs)
        return original(*args, **kwargs)

    monkeypatch.setattr(module, name, wrapped)
    return state


def _v_suite_infra(original, *args, **kwargs):
    return replace(original(*args, **kwargs), status="INFRA_ERROR")


def _v_cleanup_leftover(original, *args, **kwargs):
    return [*original(*args, **kwargs), "synthetic leftover after cleanup"]


def _install_value_violation(monkeypatch, env, rule_id, side):
    from tools.stage3 import dut_state

    if rule_id == "global-frozen":
        return _value_at(monkeypatch, ab_manifest, "verify_frozen", (None, None, "run.verify_frozen", 1),
                         lambda *_a, **_k: ["required case missing: synthetic-case"])
    if rule_id == "context-copy":
        def copy_without_file(manifest, out_dir, notes):
            return {"sha256": manifest.candidate_context.sha256, "context": {}}
        monkeypatch.setattr(ab_runner, "_copy_candidate_context", copy_without_file)
        return {"injected": True}
    if rule_id == "harness-identity":
        monkeypatch.setattr(ab_runner, "_harness_identity",
                            lambda: ab_runner.HarnessIdentity(platform="posix", euid=0, cap_eff=0))
        return {"injected": True}
    target = (1, side, {
        "side-frozen": "side.verify_frozen", "side-pre-tree": "side.pre_bundle_tree",
        "verify-clean": "side.verify_clean", "suite-status": "side.suite", "verify-identity": "side.verify_identity",
        "release-false": "side.verify_released", "cleanup": "side.cleanup", "post-tree": "side.post_bundle_tree",
    }.get(rule_id, ""), 1)
    if rule_id == "side-frozen":
        return _value_at(monkeypatch, ab_manifest, "verify_frozen", target, lambda *_a, **_k: ["synthetic drift"])
    if rule_id in {"side-pre-tree", "post-tree"}:
        return _value_at(monkeypatch, ab_manifest, "bundle_tree_sha256", target, lambda *_a, **_k: "e" * 64)
    if rule_id == "verify-clean":
        return _value_at(monkeypatch, dut_state, "verify_clean", target, lambda *_a, **_k: ["synthetic not fresh"])
    if rule_id == "suite-status":
        return _value_at(monkeypatch, suites, "run_side", target, _v_suite_infra)
    if rule_id == "verify-identity":
        return _value_at(monkeypatch, suites, "verify_run_identity", target,
                         lambda *_a, **_k: ["synthetic identity mismatch"])
    if rule_id == "release-false":
        return _value_at(monkeypatch, release_check, "verify_released", target,
                         lambda *_a, **_k: release_check.ReleaseResult(False, (), 0.0))
    if rule_id == "cleanup":
        return _value_at(monkeypatch, dut_state, "cleanup_instance", target, _v_cleanup_leftover)
    if rule_id == "inventory":
        original_snapshot = release_check.snapshot_from_endpoints

        def snapshot_then_remove(path, *args, **kwargs):
            snapshot = original_snapshot(path, *args, **kwargs)
            if Path(path).parent.parent.name == "r1-B":
                Path(path).unlink()
            return snapshot

        monkeypatch.setattr(release_check, "snapshot_from_endpoints", snapshot_then_remove)
        return {"injected": True}
    if rule_id == "combine-baseline":
        env.functest.set(env.m.case_ids[0], side="A", verdict="FAIL")
        return {"injected": True}
    raise AssertionError(rule_id)


# (id, 側別, 各側前置狀態, 手寫 §3 值事件列；每列 (point, reason, kind, 階段))
_VALUE_RULES = (
    ("global-frozen", (None,), {None: ("N",)}, "global",
     (("run.verify_frozen", "HARNESS_CASE_SET_INCOMPLETE", "value", "block_sides", "run_only"),)),
    ("context-copy", (None,), {None: ("N",)}, "global",
     (("run.context_copy", "HARNESS_MANIFEST_DRIFT", "value", "block_sides", "run_only"),
      ("run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "value", "none", "run_only"))),
    ("harness-identity", (None,), {None: ("N",)}, "global",
     (("run.harness_identity", "HARNESS_RELEASE_UNCONFIRMED", "value", "block_sides", "run_only"),)),
    ("side-frozen", _SIDE_AB, {"A": ("N",), "B": ("N", "Sa")}, "side_pre",
     (("side.verify_frozen", "HARNESS_MANIFEST_DRIFT", "value", "block_sides", "round_abort"),)),
    ("side-pre-tree", _SIDE_AB, {"A": ("N",), "B": ("N", "Sa")}, "side_pre",
     (("side.pre_bundle_tree", "HARNESS_MANIFEST_DRIFT", "value", "block_sides", "round_abort"),)),
    ("verify-clean", _SIDE_AB, {"A": ("N",), "B": ("N", "Sa")}, "side_pre",
     (("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", "value", "block_sides", "round_abort"),
      ("side.release_result", "HARNESS_RELEASE_UNCONFIRMED", "value", "block_sides", "round_abort"),
      ("run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "value", "none", "run_only"))),
    # suite INFRA 值後仍完成身分驗證與收集（Q3）：B 的已驗證 FAIL 在 suite 事件之後入冊，FAIL reason 取該 abort。
    ("suite-status", _SIDE_AB, {"A": ("N",), "B": ("N", "F")}, "side_collect_after",
     (("side.suite_status", "HARNESS_SUITE_INFRA_ERROR", "value", "block_sides", "round_abort"),)),
    ("verify-identity", _SIDE_AB, {"A": ("N",), "B": ("N", "F", "Sa")}, "side_pre",
     (("side.verify_identity", "HARNESS_ARTIFACT_MISMATCH", "value", "block_sides", "round_abort"),)),
    ("release-false", _SIDE_AB, {"A": ("N", "Sa"), "B": ("N", "F")}, "side_post",
     (("side.release_result", "HARNESS_RELEASE_UNCONFIRMED", "value", "block_sides", "round_abort"),)),
    ("cleanup", _SIDE_AB, {"A": ("N", "Sa"), "B": ("N", "F")}, "side_post",
     (("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", "value", "block_sides", "round_abort"),)),
    ("post-tree", _SIDE_AB, {"A": ("N", "Sa"), "B": ("N", "F")}, "side_post",
     (("side.post_bundle_tree", "HARNESS_MANIFEST_DRIFT", "value", "block_sides", "round_abort"),)),
    ("inventory", (None,), {None: ("N", "F")}, "finish",
     (("run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "value", "none", "run_only"),)),
    ("combine-baseline", (None,), {None: ("N",)}, "combine",
     (("round.combine", "HARNESS_BASELINE_INVALID", "decision", "none", "round_combine"),)),
)


def _value_rule_cases():
    cases = []
    for rule_id, sides, prestates, phase, rows in _VALUE_RULES:
        for side in sides:
            for prestate in prestates[side]:
                cases.append(pytest.param(rule_id, side, prestate, phase, rows,
                                          id=f"{rule_id}-{side or 'run'}-{prestate}"))
    return cases


def _value_expected_rows(side, prestate, phase, rows, sources):
    """V 表的手寫預期序列（§3.2～§3.6）；也供 reason_use 可觀察性檢查共用。"""
    expected = []

    def emit(point, verdict, reason, *, round=None, row_side=None, stop="none", use="run_only", kind="value"):
        expected.append(_oracle_event(len(expected) + 1, verdict, reason, round=round, side=row_side,
                                      use=use, stop=stop, point=point, kind=kind))

    def a_events():
        if prestate == "Sa":
            emit("side.collect_findings", "FAIL", None, round=1, row_side="A", use="finding", kind="finding")

    def b_events():
        for _source in sources:
            emit("side.collect_findings", "FAIL", None, round=1, row_side="B", use="finding", kind="finding")

    def value_rows():
        for point, reason, kind, stop, use in rows:
            round_number = 1 if use != "run_only" else None
            row_side = side if point.startswith("side.") else None
            emit(point, "BASELINE_INVALID" if kind == "decision" else "INFRA_ERROR", reason,
                 round=round_number, row_side=row_side, stop=stop, use=use, kind=kind)

    if phase == "global":
        value_rows()
    elif phase == "side_pre":
        if side == "B":
            a_events()
        value_rows()
    elif phase == "side_collect_after":
        if side == "B":
            a_events()
        value_rows()
        if side == "B":
            b_events()
    elif phase == "side_post":
        a_events()
        if side == "B":
            b_events()
        value_rows()
    elif phase == "finish":
        a_events()
        b_events()
        emit("round.combine", "FAIL" if prestate != "N" else "PASS", None, round=1, use="round_combine",
             kind="decision")
        value_rows()
    elif phase == "combine":
        value_rows()
    else:
        raise AssertionError(phase)
    return expected


@pytest.mark.parametrize(("rule_id", "side", "prestate", "phase", "rows"), _value_rule_cases())
def test_run_ab_value_violations_match_handwritten_rule_oracle(
    tmp_path, monkeypatch, rule_id, side, prestate, phase, rows,
):
    """§3.2～§3.6 的 V 列（正常回傳的違規值）依可達性逐側、逐前置狀態做完整序列比對。

    不可達者：全域 V 之後不啟動側別（只有 N）；收集前的 V 都 block_sides，B 的 FAIL 不會成為已驗證
    （verify-identity 的 B 以 F 檔案驗證「存在但未驗證」）；A 收尾 V 之後 B 不啟動，A 用 Sa 作 FAIL 前置；
    combine 的 BASELINE_INVALID 與 F 同時存在時 combine 依 T7 判 FAIL，另列於 F 格以外。
    """
    env = _prestate_env(tmp_path, monkeypatch, prestate)
    state = _install_value_violation(monkeypatch, env, rule_id, side)
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    captured = _capture_run_state(monkeypatch)
    result = _run(tmp_path, env)
    report = _report(result)
    assert state["injected"], rule_id
    sources = env.failure_sources("B", 1) if prestate == "F" else []
    expected = _value_expected_rows(side, prestate, phase, rows, sources)
    _assert_public_events_match_oracle(report, expected, (("A", "B"),))
    assert (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)


# ---- 第 10 輪：審查重現（R10-01～R10-05），先紅後修 ----------------------------------------------


def _combine_then_raise(monkeypatch, injected):
    """先以同一份 diff 跑真實 T7 combine 記下其判定，再拋出注入故障（模擬 combine 依賴失敗）。"""
    original = ab_verdict.combine
    real = []

    def combine(*args, **kwargs):
        real.append(original(*args, **kwargs))
        raise injected

    monkeypatch.setattr(ab_verdict, "combine", combine)
    return real


def _run_expecting(tmp_path, env, injected, **kwargs):
    if isinstance(injected, Exception):
        return _run(tmp_path, env, **kwargs)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env, **kwargs)
    assert excinfo.value is injected
    return None


def _read_out_report(tmp_path):
    text = (tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8")
    _assert_report_has_no_exception_text(text)
    return json.loads(text)


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt"])
def test_r10_01_a_only_cross_side_difference_survives_combine_failure(tmp_path, monkeypatch, exception_kind):
    """R10-01：A 多一筆有效 CLI 呼叫；真實 T7 回 side=a、source_refs.b=None 的產品 FAIL。

    T7 combine 對任何 collect_product_failures 列都先判 FAIL（優先於 INFRA／BASELINE_INVALID），所以這一列必須
    在 combine 前入冊、保留 A 來源方向與 r1-A 報告位置；combine 的 G 只讓 reason 變 COMPARATOR_ERROR（I5b），
    K 讓 reason 變 ABORTED 並重拋原 K。
    """
    env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    _add_extra_cli_call(env, side_label="A", case_id=case_id)
    rows_seen = []
    original_collect = ab_verdict.collect_product_failures

    def collect(*args, **kwargs):
        rows = original_collect(*args, **kwargs)
        rows_seen.append(rows)
        return rows

    monkeypatch.setattr(ab_verdict, "collect_product_failures", collect)
    injected, exception_type = _differential_exception(exception_kind)
    real_combine = _combine_then_raise(monkeypatch, injected)
    result = _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    # 第 1 次是 T6 在 combine 前的呼叫；真實 combine 內部也會呼叫一次同一函式。
    assert rows_seen and len(rows_seen[0]) == 1
    t7_row = rows_seen[0][0]
    assert (t7_row["side"], t7_row["case"], t7_row["kind"], t7_row["source_refs"]["b"]) == (
        "a", case_id, "call_count", None)
    assert real_combine and real_combine[0][:2] == ("FAIL", None)
    expected = ("FAIL", "HARNESS_COMPARATOR_ERROR") if exception_kind == "runtime-error" else (
        "FAIL", "HARNESS_ABORTED")
    assert (report["verdict"], report["reason_code"]) == expected
    assert result is None or (result.verdict, result.reason_code) == expected
    rows = [row for row in report["product_failures"] if row["case"] == case_id]
    assert len(rows) == 1
    assert (rows[0]["side"], rows[0]["round"], rows[0]["report_ref"]) == ("a", 1, "r1-A/report")
    assert rows[0]["source_ref"] == t7_row["source_ref"]
    source = Path(rows[0]["source_ref"].partition("#")[0])
    assert (tmp_path / "out" / rows[0]["report_ref"] / source).is_file()
    assert report["baseline_failures"] == []
    general = exception_kind == "runtime-error"
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "FAIL", None, round=1, side="A", point="round.collect_product_failures",
                      kind="finding", use="finding"),
        _oracle_event(2, "INFRA_ERROR" if general else "ABORTED",
                      "HARNESS_COMPARATOR_ERROR" if general else "HARNESS_ABORTED", round=1,
                      point="round.combine", kind="exception", stop="none" if general else "stop_run",
                      use="round_comparator" if general else "round_abort", exception_type=exception_type),
    ], (("A", "B"),))


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt"])
def test_r10_01_diff_safety_source_survives_side_collection_errors_and_combine_failure(
    tmp_path, monkeypatch, exception_kind,
):
    """R10-01：B 的真實 comparison.json 有 invariant FAIL，B 單側收集兩次 G，只有 diff 的 safety_violations 帶它。

    diff 已核實的安全來源在 combine 前立即入冊（T7 combine 對 safety_violations 一律判 FAIL）；combine G →
    FAIL／COMPARATOR_ERROR，K → FAIL／ABORTED 並重拋原 K。收集 G 是 run_only，不改 FAIL reason。
    """
    env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    env.functest.set(case_id, side="B", invariants=(("zero_tx_on_reject", "FAIL"),))
    for attempt in (1, 2):
        _inject_exception_at(monkeypatch, env, "diff.collect_side_findings",
                             RuntimeError(_SECRET_MESSAGE, _SECRET_PATH),
                             round_number=1, side_label="B", attempt_number=attempt)
    injected, exception_type = _differential_exception(exception_kind)
    real_combine = _combine_then_raise(monkeypatch, injected)
    result = _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    token = f"B:{case_id}:zero_tx_on_reject"
    assert real_combine and real_combine[0][:2] == ("FAIL", None)
    expected = ("FAIL", "HARNESS_COMPARATOR_ERROR") if exception_kind == "runtime-error" else (
        "FAIL", "HARNESS_ABORTED")
    assert (report["verdict"], report["reason_code"]) == expected
    assert result is None or (result.verdict, result.reason_code) == expected
    assert report["safety_violations"] == [token]
    assert report["safety_findings"] == [{"token": token, "round": 1, "report_ref": "r1-B/report"}]
    general = exception_kind == "runtime-error"
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="B",
                      point="side.collect_findings", kind="exception", attempt=1, exception_type="RuntimeError"),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_COMPARATOR_ERROR", round=1, side="B",
                      point="side.collect_findings", kind="exception", attempt=2, exception_type="RuntimeError"),
        _oracle_event(3, "FAIL", None, round=1, side="B", point="round.diff_l15", kind="finding", use="finding"),
        _oracle_event(4, "INFRA_ERROR" if general else "ABORTED",
                      "HARNESS_COMPARATOR_ERROR" if general else "HARNESS_ABORTED", round=1,
                      point="round.combine", kind="exception", stop="none" if general else "stop_run",
                      use="round_comparator" if general else "round_abort", exception_type=exception_type),
    ], (("A", "B"),))


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
@pytest.mark.parametrize("label", ["A", "B"])
def test_r10_02_instance_observation_interrupt_still_finishes_owned_instance(
    tmp_path, monkeypatch, label, exception_kind,
):
    """R10-02：fresh_instance 已回傳後，T6 的成功觀測被打斷；所有權已在同一受保護呼叫內登記。

    finally 看得到 instance：照常 snapshot／verifier／cleanup／post-tree，各一次；故障先入冊（回傳邊界列）。
    suite 未進入、endpoints 不存在 → 真實 verifier false 與必要附件缺漏另有值事件。
    """
    env = _env(tmp_path)
    injected, exception_type = _differential_exception(exception_kind)
    state = _inject_t6_fault(monkeypatch, "observation", "side.fresh_instance", injected,
                             round_number=1, side_label=label)
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    captured = _capture_run_state(monkeypatch)
    result = _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    assert state["injected"]
    assert created == [*([("A", 1)] if label == "B" else []), (label, 1)]
    assert cleaned == created
    assert len(released) == len(created)
    verdict, reason, stop, use = _fault_fields(exception_kind, "HARNESS_SUITE_INFRA_ERROR", "block_sides",
                                               "round_abort", 1)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, verdict, reason, round=1, side=label, point="runner.run_side_call", kind="exception",
                      stop=stop, use=use, exception_type=exception_type),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side=label,
                      point="side.release_result", kind="value", stop="block_sides", use="round_abort"),
        _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", point="run.output_inventory"),
    ], (("A", "B"),))
    assert result is None or (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
@pytest.mark.parametrize("label", ["A", "B"])
def test_r10_02_cleanup_interrupted_before_entry_is_completed_exactly_once(
    tmp_path, monkeypatch, label, exception_kind,
):
    """R10-02：T6 在進入 cleanup 的依賴邊界之前被打斷；「已進入外部 cleanup」旗標尚未設定。

    故障先入冊（side.finish_owned），修補流程補做 cleanup；cleanup 恰呼叫一次、不留 RUN_DIR。
    """
    env = _env(tmp_path)
    injected, exception_type = _differential_exception(exception_kind)
    state = _inject_t6_fault(monkeypatch, "entry", "side.cleanup", injected, round_number=1, side_label=label)
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    captured = _capture_run_state(monkeypatch)
    _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    assert state["injected"]
    assert cleaned == created and (label, 1) in cleaned
    verdict, reason, stop, use = _fault_fields(exception_kind, "HARNESS_SUITE_INFRA_ERROR", "block_sides",
                                               "round_abort", 1)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, verdict, reason, round=1, side=label, point="side.finish_owned", kind="exception",
                      stop=stop, use=use, exception_type=exception_type),
    ], (("A", "B"),))
    events = captured["state"].journal.events
    cleanup_events = [event for event in events if event["point"] == "side.cleanup" and event["side"] == label]
    assert [event["kind"] for event in cleanup_events] == ["observation"]
    _assert_owned_instances_finished(events, created, cleaned)


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_r10_02_cleanup_result_saved_before_observation_interrupt_is_recorded_without_second_call(
    tmp_path, monkeypatch, exception_kind,
):
    """R10-02：外部 cleanup 已進入並回傳違規，T6 觀測才被打斷；不重複呼叫，依已保存的實際結果記值事件。"""
    from tools.stage3 import dut_state

    env = _env(tmp_path)
    _value_at(monkeypatch, dut_state, "cleanup_instance", (1, "A", "side.cleanup", 1), _v_cleanup_leftover)
    injected, exception_type = _differential_exception(exception_kind)
    _inject_t6_fault(monkeypatch, "observation", "side.cleanup", injected, round_number=1, side_label="A")
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    assert created == cleaned == [("A", 1)]
    verdict, reason, stop, use = _fault_fields(exception_kind, "HARNESS_SUITE_INFRA_ERROR", "block_sides",
                                               "round_abort", 1)
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, verdict, reason, round=1, side="A", point="side.finish_owned", kind="exception",
                      stop=stop, use=use, exception_type=exception_type),
        _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.cleanup_result", kind="value", stop="block_sides", use="round_abort"),
    ], (("A", "B"),))
    side_a = next(side for side in report["sides"] if side["label"] == "A")
    assert side_a["cleanup_violations"] == ["synthetic leftover after cleanup"]


class _UnprintableInterrupt(KeyboardInterrupt):
    """R10-03：__str__／__repr__ 本身會拋錯的中斷物件。"""

    def __str__(self):
        raise RuntimeError("__str__ must not be called in a catch")

    def __repr__(self):
        raise RuntimeError("__repr__ must not be called in a catch")


class _UnprintableError(RuntimeError):
    def __str__(self):
        raise ValueError("__str__ must not be called in a catch")

    def __repr__(self):
        raise ValueError("__repr__ must not be called in a catch")


@pytest.mark.parametrize("case", ["report-build-interrupt", "report-build-error", "comparator-error",
                                  "release-error", "two-report-failures"])
def test_r10_03_catch_blocks_never_format_unprintable_exceptions(tmp_path, monkeypatch, case):
    """R10-03：catch 內的診斷只用型別與受控碼；例外的 __str__ 拋錯不得蓋過首個中斷或繞過重試。"""
    env = _env(tmp_path)
    if case == "report-build-interrupt":
        injected = _UnprintableInterrupt()
        _inject_exception_at(monkeypatch, env, "report.build", injected)
        with pytest.raises(BaseException) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        report = _read_out_report(tmp_path)
        _assert_public_events_match_oracle(report, [
            _oracle_event(1, "PASS", None, round=1, point="round.combine", kind="decision", use="round_combine"),
            _oracle_event(2, "ABORTED", "HARNESS_ABORTED", point="run.report_build", kind="exception",
                          stop="stop_run", exception_type="_UnprintableInterrupt"),
        ], (("A", "B"),))
        return
    if case == "two-report-failures":
        def fail_build(*_args, **_kwargs):
            raise _UnprintableError()

        monkeypatch.setattr(ab_runner, "_build_report", fail_build)
        with pytest.raises(RuntimeError) as excinfo:
            _run(tmp_path, env)
        assert type(excinfo.value) is RuntimeError
        assert isinstance(excinfo.value.__cause__, _UnprintableError)
        assert "_UnprintableError" in excinfo.value.args[0]
        return
    target = {"report-build-error": "report.build", "comparator-error": "diff.diff_l15",
              "release-error": "release.snapshot_from_endpoints"}[case]
    _inject_exception_at(monkeypatch, env, target, _UnprintableError(), side_label="A" if case == "release-error" else None,
                         round_number=1 if case != "report-build-error" else None)
    result = _run(tmp_path, env)
    report = _read_out_report(tmp_path)
    assert (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])
    assert any(event["exception_type"] == "_UnprintableError" for event in report["events"])
    assert any("_UnprintableError" in note for note in [
        *report["notes"], *(note for item in report["rounds"] for note in item["notes"]),
        *(side["release"]["error"] for side in report["sides"] if side["release"] and "error" in side["release"]),
    ])


_R10_04_CASES = (
    # H：HarnessError.detail 含路徑與密碼（plan 第 5.6 步的 release.error 也只記型別與受控碼）
    *((f"harness-{name}", alias, round_number, side) for name, alias, round_number, side in (
        ("fresh-instance", "dut.fresh_instance", 1, "B"), ("verify-clean", "dut.verify_clean", 1, "B"),
        ("suite", "suites.run_side", 1, "B"), ("release-paths", "suites.release_match_paths", 1, "A"),
        ("snapshot", "release.snapshot_from_endpoints", 1, "A"), ("verifier", "release.verify_released", 1, "B"),
        ("cleanup", "dut.cleanup_instance", 1, "B"), ("collect", "diff.collect_side_findings", 1, "B"),
        ("diff", "diff.diff_l15", 1, None), ("combine", "verdict.combine", 1, None),
        ("global-frozen", "manifest.verify_frozen_global", None, None),
    )),
    # 報告重試（各階段第 1 次失敗、第 2 次寫出）、比較錯誤、collect 重試，各以 G 與字串 code 的 SystemExit 注入
    *((f"{kind}-{name}", alias, round_number, side) for kind in ("general", "exit-text")
      for name, alias, round_number, side in (
          ("report-build", "report.build", None, None), ("report-dumps", "report.dumps", None, None),
          ("report-write", "report.atomic_write", None, None), ("result-projection", "runner.final_result", None, None),
          ("compare-registered", "verdict.load_registered_changes", 1, None),
          ("compare-products", "verdict.collect_product_failures", 1, None),
          ("collect-retry", "diff.collect_side_findings", 1, "B"),
          ("release-verifier", "release.verify_released", 1, "A"),
      )),
)


@pytest.mark.parametrize(("case_id", "alias", "round_number", "side"), _R10_04_CASES,
                         ids=[case[0] for case in _R10_04_CASES])
def test_r10_04_report_never_serializes_exception_text(tmp_path, monkeypatch, case_id, alias, round_number, side):
    """R10-04（2026-12-03 裁決）：報告任何欄位都不得寫入完整例外字串，只記型別名稱與受控原因碼。

    規則表的每個接點已在 test_run_ab_events_match_handwritten_rule_oracle_for_single_faults 以帶路徑與密碼的
    G／K／S（SystemExit 為字串 code）注入並做同一個整份報告斷言；HarnessError 規則表格亦同。本測試補：
    每個 H 接點的 detail、報告三個階段與結果投影的重試、比較錯誤、collect 重試與 release.error 欄位。
    """
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    if case_id.startswith("harness-"):
        code = {"harness-fresh-instance": "HARNESS_DUT_NOT_CLEAN", "harness-verify-clean": "HARNESS_DUT_NOT_CLEAN",
                "harness-global-frozen": "HARNESS_MANIFEST_DRIFT"}.get(case_id, "HARNESS_RELEASE_UNCONFIRMED")
        if case_id in {"harness-collect", "harness-diff", "harness-combine"}:
            code = "HARNESS_COMPARATOR_ERROR"
        injected = HarnessError(code, _SECRET_MESSAGE)
    elif case_id.startswith("exit-text-"):
        injected = SystemExit(_SECRET_MESSAGE)
    else:
        injected = RuntimeError(_SECRET_MESSAGE, _SECRET_PATH)
    state = _inject_exception_at(monkeypatch, env, alias, injected, round_number=round_number, side_label=side)
    _run_expecting(tmp_path, env, injected)
    assert state["injected"], case_id
    report = _read_out_report(tmp_path)
    for event in report["events"]:
        assert set(event) <= {"seq", "kind", "point", "round", "side", "attempt", "verdict", "reason_code",
                              "stop", "cause_seq", "exception_type", "exit_code"}
        if event.get("exception_type") == "SystemExit":
            assert "exit_code" not in event
    if case_id in {"harness-snapshot", "general-release-verifier", "exit-text-release-verifier",
                   "harness-release-paths"}:
        side_a = next(item for item in report["sides"] if item["label"] == "A")
        assert side_a["release"]["error"].endswith(("HarnessError(HARNESS_RELEASE_UNCONFIRMED)", "RuntimeError",
                                                    "SystemExit"))


@pytest.mark.parametrize("stimulus", ["keyboard-interrupt", "runtime-error", "violations"])
def test_r10_05_unverified_side_keeps_real_safety_source_as_unverified_diagnostic(
    tmp_path, monkeypatch, stimulus,
):
    """R10-05：B 的真實 comparison.json 有 invariant FAIL，但身分驗證被打斷／失敗；真實 parser 回的安全來源
    以明確的未驗證狀態（token、輪、側、報告位置）保留，不升格為 safety FAIL。"""
    env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    env.functest.set(case_id, side="B", invariants=(("zero_tx_on_reject", "FAIL"),))
    parsed = []
    original_collect = ab_diff.collect_side_findings

    def collect(*args, **kwargs):
        found = original_collect(*args, **kwargs)
        parsed.append((kwargs.get("side"), list(found["safety_violations"])))
        return found

    monkeypatch.setattr(ab_diff, "collect_side_findings", collect)
    if stimulus == "violations":
        _value_at(monkeypatch, suites, "verify_run_identity", (1, "B", "side.verify_identity", 1),
                  lambda *_a, **_k: ["synthetic identity mismatch"])
        injected = None
    else:
        injected, _type = _differential_exception(stimulus)
        _inject_exception_at(monkeypatch, env, "suites.verify_run_identity", injected, round_number=1,
                             side_label="B")
    if injected is None or isinstance(injected, Exception):
        _run(tmp_path, env)
    else:
        _run_expecting(tmp_path, env, injected)
    report = _read_out_report(tmp_path)

    token = f"B:{case_id}:zero_tx_on_reject"
    assert ("b", [token]) in parsed
    assert report["safety_violations"] == []
    assert report["safety_findings"] == []
    assert report["product_failures"] == []
    rows = [row for row in report["unverified_failures"] if row.get("token") == token]
    assert len(rows) == 1
    assert {key: rows[0][key] for key in ("side", "case", "invariant", "round", "report_ref", "status", "kind")} == {
        "side": "b", "case": case_id, "invariant": "zero_tx_on_reject", "round": 1,
        "report_ref": "r1-B/report", "status": "unverified", "kind": "safety_violation",
    }
    assert rows[0]["unverified_reason"]
    assert report["verdict"] != "FAIL"


# ---- 第 10 輪裁決後續（2026-12-03「T6-1 第 10 輪 Claude 修正的待決事項（5 項）」） ---------------


class _RogueCodeHarnessError(HarnessError):
    """子類別在建構後自行改寫 code（形狀像原因碼，但不在登錄表）。"""

    def __init__(self, detail):
        super().__init__("HARNESS_RELEASE_UNCONFIRMED", detail)
        self.code = "HARNESS_ROGUE_NOT_REGISTERED"


def _label_case_exception(case, registered_code):
    if case == "runtime-error":
        return RuntimeError(_SECRET_MESSAGE, _SECRET_PATH)
    if case == "oserror-with-path":
        return OSError(2, f"No such file: {_SECRET_TOKEN}", _SECRET_PATH)
    if case == "tampered-code":
        exc = HarnessError(registered_code, _SECRET_MESSAGE)
        exc.code = "HARNESS_NOT_IN_REGISTRY"   # 形狀合法，但不是受控列舉
        return exc
    if case == "rogue-subclass-code":
        return _RogueCodeHarnessError(_SECRET_MESSAGE)
    if case == "registered":
        return HarnessError(registered_code, _SECRET_MESSAGE)
    raise AssertionError(case)


_LABEL_LOCATIONS = {
    # 位置：(注入別名, 輪, 側, 合法 code, 報告中的取值方式, 前綴)
    "notes": ("report.build", None, None, "HARNESS_SUITE_INFRA_ERROR",
              lambda report: report["notes"], "報告收尾第 1 次失敗：run.report_build: "),
    "release-error": ("release.snapshot_from_endpoints", 1, "A", "HARNESS_RELEASE_UNCONFIRMED",
                      lambda report: [side["release"]["error"] for side in report["sides"]
                                      if side["label"] == "A"], "side.snapshot failed: "),
    "comparator-notes": ("diff.diff_l15", 1, None, "HARNESS_COMPARATOR_ERROR",
                         lambda report: report["rounds"][0]["notes"], "comparator failed: round.diff_l15: "),
}
_LABEL_EXPECTED = {
    "runtime-error": lambda code: "RuntimeError",
    "oserror-with-path": lambda code: "FileNotFoundError",
    "tampered-code": lambda code: "HarnessError",
    "rogue-subclass-code": lambda code: "_RogueCodeHarnessError",
    "registered": lambda code: f"HarnessError({code})",
}


@pytest.mark.parametrize("location", sorted(_LABEL_LOCATIONS))
@pytest.mark.parametrize("case", sorted(_LABEL_EXPECTED))
def test_report_exception_label_uses_only_registered_reason_codes(tmp_path, monkeypatch, location, case):
    """裁決第 1 項的條件：報告中的例外表示是「型別名稱」，只有 code 在原因碼登錄表（HarnessError 建構時
    使用的同一份）內才加 ``(<code>)``；沒有 code 的一般例外、被改掉的 code、子類別自設的 code 都只記型別。
    涵蓋 notes（報告重試）、release.error 與比較器 notes 三個位置，且整份報告不含 detail 或例外字串。
    """
    alias, round_number, side, registered_code, extract, prefix = _LABEL_LOCATIONS[location]
    env = _env(tmp_path)
    injected = _label_case_exception(case, registered_code)
    state = _inject_exception_at(monkeypatch, env, alias, injected, round_number=round_number, side_label=side)
    _run(tmp_path, env)
    assert state["injected"]
    report = _read_out_report(tmp_path)
    expected = prefix + _LABEL_EXPECTED[case](registered_code)
    assert expected in extract(report), (location, case, extract(report))
    assert "HARNESS_NOT_IN_REGISTRY" not in json.dumps(report, ensure_ascii=False)
    assert "HARNESS_ROGUE_NOT_REGISTERED" not in json.dumps(report, ensure_ascii=False)


@pytest.mark.parametrize("stage", ["derived-release-result", "cleanup-result"])
@pytest.mark.parametrize(("first", "second"), [("runtime-error", "runtime-error"),
                                                ("keyboard-interrupt", "system-exit")],
                         ids=["g-then-g", "k-then-s"])
def test_finish_stage_candidate_emission_failing_twice_still_reports_and_finishes(
    tmp_path, monkeypatch, stage, first, second,
):
    """裁決第 3 項：收尾段的候選入冊本身連續兩次失敗（emit 注入，失敗的是 ``_emit_candidate``，不是該段
    其他 T6 程式）。第 20 輪（D3）：每段最多重做到故障模型的兩個中斷加 1 次，所以兩次失敗後第三次執行該段，
    應有的事件（target）恰好一筆；放棄只留給三個以上的失敗（模型外的已知限制）。最終 verdict 不是 PASS、報告
    有寫出、兩筆故障事件（``side.finish_owned`` attempt 1 與 2）都在 events，且該 instance 的其餘收尾步驟
    （cleanup、tree 核對）仍執行（I9）。修前（兩次後放棄）target 事件遺失。第一、二次失敗為兩個一般例外
    （g-then-g，不是 K／S）時同樣適用：段落迴圈對一般例外與中斷一視同仁。
    多事件表的 ``finish-stage-fails-twice-then-abandoned`` 是同一機制的 value 版本。
    """
    from tools.stage3 import dut_state

    env = _env(tmp_path)
    captured = _capture_run_state(monkeypatch)
    if stage == "derived-release-result":
        # snapshot 一般例外 → 合成未確認 release，derived 的 side.release_result 入冊連續兩次失敗。
        _inject_exception_at(monkeypatch, env, "release.snapshot_from_endpoints",
                             HarnessError("HARNESS_RELEASE_UNCONFIRMED", _SECRET_MESSAGE),
                             round_number=1, side_label="A")
        target = "side.release_result"
    else:
        # cleanup 回傳違規 → side.cleanup_result 值事件入冊連續兩次失敗。
        _value_at(monkeypatch, dut_state, "cleanup_instance", (1, "A", "side.cleanup", 1), _v_cleanup_leftover)
        target = "side.cleanup_result"
    first_exception, first_type = _differential_exception(first)
    second_exception, second_type = _differential_exception(second)
    # 後安裝者先觸發：第 1 次入冊拋 first，第 2 次（同段重做）拋 second。
    _inject_t6_fault(monkeypatch, "emit", target, second_exception, round_number=1, side_label="A")
    _inject_t6_fault(monkeypatch, "emit", target, first_exception, round_number=1, side_label="A")
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    expected_raise = first_exception if first != "runtime-error" else None
    result = _run_expecting(tmp_path, env, expected_raise if expected_raise is not None else RuntimeError())
    report = _read_out_report(tmp_path)

    assert report["verdict"] != "PASS"
    assert result is None or result.verdict != "PASS"
    faults = [event for event in report["events"] if event["point"] == "side.finish_owned"]
    assert [(event["attempt"], event["exception_type"]) for event in faults] == [(1, first_type), (2, second_type)]
    assert sum(1 for event in report["events"] if event["point"] == target) == 1
    rows = []
    if stage == "derived-release-result":
        rows.append(_xf("runtime-error", "side.snapshot", "HARNESS_RELEASE_UNCONFIRMED", "block_sides",
                        "round_abort", r=1, s="A"))
        rows[-1]["exception_type"] = "HarnessError"
    rows.append(_xf(first, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
                    r=1, s="A", attempt=1))
    rows.append(_xf(second, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
                    r=1, s="A", attempt=2))
    if stage == "derived-release-result":
        rows.append(_xv(target, "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A", kind="derived", cause=3))
    else:
        rows.append(_xv(target, "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A"))
    _assert_public_events_match_oracle(report, _oracle_rows(rows), (("A", "B"),))
    assert created == cleaned == [("A", 1)]
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)


# ---- §8.3／§8.4／§8.5：多事件整合格（完整候選序列＋decision＋原物件＋I9） ------------------------

G, K, S = "runtime-error", "keyboard-interrupt", "system-exit"
_ONE = (("A", "B"),)
_TWO = (("A", "B"), ("B", "A"))


def _xf(kind, point, reason, stop, use, *, r=None, s=None, attempt=1):
    """手寫故障列：K／S 套 E1／E2，G 依接點列（point, reason, stop, use）。"""
    verdict, code, fault_stop, fault_use = _fault_fields(kind, reason, stop, use, r)
    return {"point": point, "verdict": verdict, "reason_code": code, "round": r, "side": s,
            "stop": fault_stop, "use": fault_use, "kind": "exception", "attempt": attempt,
            "exception_type": _TYPE_NAMES[kind]}


def _xv(point, reason, *, r=None, s=None, stop="block_sides", use="round_abort", kind="value", cause=None,
        verdict="INFRA_ERROR", attempt=1):
    """手寫值／derived 列；cause 為同一預期序列內的 1 起算位置。"""
    return {"point": point, "verdict": verdict, "reason_code": reason, "round": r, "side": s, "stop": stop,
            "use": use, "kind": kind, "attempt": attempt, "cause": cause}


def _xfind(point, s, r=1):
    return _xv(point, None, r=r, s=s, stop="none", use="finding", kind="finding", verdict="FAIL")


def _xcomb(verdict, r=1, reason=None):
    return _xv("round.combine", reason, r=r, stop="none", use="round_combine", kind="decision", verdict=verdict)


def _xcollect(kind, s, r=1, attempt=1):
    return _xf(kind, "side.collect_findings", "HARNESS_COMPARATOR_ERROR", "none", "run_only", r=r, s=s,
               attempt=attempt)


def _xrelease(s, r=1, *, cause=None):
    if cause is None:
        return _xv("side.release_result", "HARNESS_RELEASE_UNCONFIRMED", r=r, s=s)
    return _xv("side.release_result", "HARNESS_RELEASE_UNCONFIRMED", r=r, s=s, kind="derived", cause=cause)


def _xinventory(*, cause=None, kind=None):
    if cause is not None:
        return _xv("run.output_inventory_incomplete", "HARNESS_SUITE_INFRA_ERROR", stop="none", use="run_only",
                   kind="derived", cause=cause)
    return _xv("run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", stop="none", use="run_only")


def _xcompare(kind, point, r=1):
    return _xf(kind, point, "HARNESS_COMPARATOR_ERROR", "none", "round_comparator", r=r)


def _xreport(kind, stage, attempt):
    return _xf(kind, f"run.report_{stage}", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", attempt=attempt)


def _oracle_rows(rows):
    events = []
    for index, row in enumerate(rows, start=1):
        events.append(_oracle_event(
            index, row["verdict"], row["reason_code"], round=row["round"], side=row["side"], use=row["use"],
            stop=row["stop"], point=row["point"], kind=row["kind"], attempt=row["attempt"],
            cause_seq=row.get("cause"), exception_type=row.get("exception_type"), order=row.get("order"),
        ))
    return events


def _install_scenario_injection(monkeypatch, env, spec):
    """注入規格：("dep", 別名, 型別, 輪, 側, 次)、("t6", 模式, 接點, 型別, 輪, 側)、("value", 規則, 側, 輪)、
    ("cmd", 側, 輪, 型別)（真 func-test 命令中途）。回傳 (注入物件或 None, 狀態)。"""
    tag = spec[0]
    if tag == "dep":
        _tag, alias, kind, round_number, side, attempt = spec
        exception, _type = _differential_exception(kind)
        return exception, _inject_exception_at(monkeypatch, env, alias, exception, round_number=round_number,
                                               side_label=side, attempt_number=attempt)
    if tag == "t6":
        _tag, mode, point, kind, round_number, side = spec
        exception, _type = _differential_exception(kind)
        return exception, _inject_t6_fault(monkeypatch, mode, point, exception, round_number=round_number,
                                           side_label=side)
    if tag == "value":
        _tag, rule_id, side, round_number = spec
        if round_number == 1 or rule_id in {"global-frozen", "harness-identity", "context-copy", "inventory",
                                             "combine-baseline"}:
            return None, _install_value_violation(monkeypatch, env, rule_id, side)
        from tools.stage3 import dut_state
        phase, module, name, make = {
            "release-false": ("side.verify_released", release_check, "verify_released",
                              lambda *_a, **_k: release_check.ReleaseResult(False, (), 0.0)),
            "cleanup": ("side.cleanup", dut_state, "cleanup_instance", _v_cleanup_leftover),
            "verify-clean": ("side.verify_clean", dut_state, "verify_clean", lambda *_a, **_k: ["synthetic not fresh"]),
        }[rule_id]
        return None, _value_at(monkeypatch, module, name, (round_number, side, phase, 1), make)
    if tag == "suite-code":
        _tag, side, code = spec

        def infra_with_code(original, *args, **kwargs):
            return replace(original(*args, **kwargs), status="INFRA_ERROR", notes=(f"{code}: synthetic",))

        return None, _value_at(monkeypatch, suites, "run_side", (1, side, "side.suite", 1), infra_with_code)
    if tag == "cmd":
        _tag, side, round_number, kind = spec
        exception, _type = _differential_exception(kind)
        state = {"injected": False}

        def interrupt(phase, argv, call_env, call_side, round_, run_index):
            if call_side == side and round_ == round_number and not state["injected"]:
                state["injected"] = True
                raise exception

        env.functest.after_run_files_before_root_report = interrupt
        return exception, state
    if tag == "a-fail":
        _tag, round_number = spec
        env.functest.set(env.m.case_ids[0], side="A", round=round_number, verdict="FAIL")
        return None, {"injected": True}
    raise AssertionError(spec)


def _scenario(scenario_id, rows, injections, *, prestate="N", reverify=False, rethrow=None, no_report=False,
              b_fail_rounds=None):
    """多事件格：rows 為手寫預期列（佔位見 _expand_rows），rethrow 為應重拋的注入序號。"""
    return pytest.param({"rows": rows, "injections": injections, "prestate": prestate, "reverify": reverify,
                         "rethrow": rethrow, "no_report": no_report, "b_fail_rounds": b_fail_rounds},
                        id=scenario_id)


_SECTION_PAIR_SCENARIOS = (
    # §8.3 G→V／V→G、G→G、V→V（同級與跨級），以及六個區段（P 前置、S 側別本體、C 收集、R 釋放、
    # M 比較、F 收尾）的區段對。兩種順序都列；不可達的逆序理由見 test 的 docstring。
    _scenario("p-p-boot-g-then-frozen-v", [
        _xf(G, "run.boot_ticks", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only"),
        _xv("run.verify_frozen", "HARNESS_CASE_SET_INCOMPLETE", use="run_only"),
    ], [("dep", "release.boot_ticks", G, None, None, None), ("value", "global-frozen", None, None)]),
    _scenario("p-p-context-g-then-boot-g", [
        _xf(G, "run.context_copy", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only"),
        _xf(G, "run.boot_ticks", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only"),
        _xinventory(),
    ], [("dep", "context.copy", G, None, None, None), ("dep", "release.boot_ticks", G, None, None, None)]),
    _scenario("p-p-boot-g-then-frozen-g", [
        _xf(G, "run.boot_ticks", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only"),
        _xf(G, "run.verify_frozen", "HARNESS_MANIFEST_DRIFT", "block_sides", "run_only"),
    ], [("dep", "release.boot_ticks", G, None, None, None),
        ("dep", "manifest.verify_frozen_global", G, None, None, None)]),
    _scenario("p-f-boot-g-then-inventory-g", [
        _xf(G, "run.boot_ticks", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only"),
        _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
    ], [("dep", "release.boot_ticks", G, None, None, None), ("dep", "inventory.output_files", G, None, None, None)]),
    _scenario("s-s-suite-v-then-identity-g", [
        _xv("side.suite_status", "HARNESS_SUITE_INFRA_ERROR", r=1, s="A"),
        _xf(G, "side.verify_identity", "HARNESS_ARTIFACT_MISMATCH", "block_sides", "round_abort", r=1, s="A"),
    ], [("value", "suite-status", "A", 1), ("dep", "suites.verify_run_identity", G, 1, "A", None)]),
    _scenario("s-c-suite-v-then-collect-g", [
        _xv("side.suite_status", "HARNESS_SUITE_INFRA_ERROR", r=1, s="A"),
        _xcollect(G, "A"),
    ], [("value", "suite-status", "A", 1), ("dep", "diff.collect_side_findings", G, 1, "A", 1)]),
    _scenario("c-s-collect-a-g-then-b-verify-clean-v", [
        _xcollect(G, "A"),
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=1, s="B"),
        _xrelease("B"),
        _xinventory(),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("value", "verify-clean", "B", 1)]),
    _scenario("s-r-suite-v-code-then-release-v", [
        _xv("side.suite_status", "HARNESS_OD09_NOT_FROZEN", r=1, s="A"),
        _xrelease("A"),
    ], [("suite-code", "A", "HARNESS_OD09_NOT_FROZEN"), ("value", "release-false", "A", 1)]),
    _scenario("s-r-verify-clean-v-then-release-v", [
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=1, s="A"),
        _xrelease("A"),
        _xinventory(),
    ], [("value", "verify-clean", "A", 1)]),
    _scenario("s-f-verify-clean-v-then-report-g", [
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=1, s="B"),
        _xrelease("B"),
        _xinventory(),
        _xreport(G, "build", 1),
    ], [("value", "verify-clean", "B", 1), ("dep", "report.build", G, None, None, None)]),
    _scenario("c-c-collect-a-g-then-collect-b-g", [
        _xcollect(G, "A"), _xcollect(G, "B"), _xcomb("PASS"),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("dep", "diff.collect_side_findings", G, 1, "B", 1)]),
    _scenario("c-c-r2-collect-b-g-then-collect-a-g", [
        _xcomb("PASS"), _xcollect(G, "B", r=2), _xcollect(G, "A", r=2), _xcomb("PASS", r=2),
    ], [("dep", "diff.collect_side_findings", G, 2, "B", 1), ("dep", "diff.collect_side_findings", G, 2, "A", 1)],
        reverify=True),
    _scenario("c-c-collect-s-then-g", [
        _xcollect(S, "A"), _xcollect(G, "A", attempt=2),
    ], [("dep", "diff.collect_side_findings", S, 1, "A", 1), ("dep", "diff.collect_side_findings", G, 1, "A", 2)],
        rethrow=0),
    _scenario("c-r-collect-g-recovered-then-release-v", [
        _xcollect(G, "A"), _xrelease("A"),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("value", "release-false", "A", 1)]),
    _scenario("c-m-collect-a-g-then-combine-g", [
        _xcollect(G, "A"), _xcompare(G, "round.combine"),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("dep", "verdict.combine", G, 1, None, None)]),
    _scenario("c-m-collect-a-g-then-combine-g-with-b-fail", [
        _xcollect(G, "A"), "B_FINDINGS", _xcompare(G, "round.combine"),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("dep", "verdict.combine", G, 1, None, None)],
        prestate="F"),
    _scenario("c-f-collect-g-then-report-g", [
        _xcollect(G, "A"), _xcomb("PASS"), _xreport(G, "build", 1),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("dep", "report.build", G, None, None, None)]),
    _scenario("r-r-release-v-then-post-tree-v", [
        _xrelease("A"), _xv("side.post_bundle_tree", "HARNESS_MANIFEST_DRIFT", r=1, s="A"),
    ], [("value", "release-false", "A", 1), ("value", "post-tree", "A", 1)]),
    _scenario("r-r-cleanup-v-then-post-tree-v", [
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B"),
        _xv("side.post_bundle_tree", "HARNESS_MANIFEST_DRIFT", r=1, s="B"),
    ], [("value", "cleanup", "B", 1), ("value", "post-tree", "B", 1)]),
    _scenario("r-r-snapshot-k-then-cleanup-k", [
        _xf(K, "side.snapshot", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="A"),
        _xrelease("A", cause=1),
        _xf(K, "side.cleanup", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="A"),
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A", kind="derived", cause=3),
    ], [("dep", "release.snapshot_from_endpoints", K, 1, "A", None), ("dep", "dut.cleanup_instance", K, 1, "A", None)],
        rethrow=0),
    _scenario("r-r-verifier-s-then-cleanup-k", [
        _xf(S, "side.verify_released", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
        _xrelease("B", cause=1),
        _xf(K, "side.cleanup", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B", kind="derived", cause=3),
    ], [("dep", "release.verify_released", S, 1, "B", None), ("dep", "dut.cleanup_instance", K, 1, "B", None)],
        rethrow=0),
    _scenario("r-f-release-v-then-inventory-g", [
        _xrelease("A"), _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
    ], [("value", "release-false", "A", 1), ("dep", "inventory.output_files", G, None, None, None)]),
    _scenario("s-f-suite-k-then-inventory-s", [
        _xf(K, "side.suite", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xrelease("A"),
        _xf(S, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
        _xv("run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", stop="none", use="run_only", attempt=2),
    ], [("dep", "suites.run_side", K, 1, "A", None), ("dep", "inventory.output_files", S, None, None, None)],
        rethrow=0),
    _scenario("m-s-r1-combine-g-then-r2-normal", [
        _xcompare(G, "round.combine"), _xcomb("PASS", r=2),
    ], [("dep", "verdict.combine", G, 1, None, None)], reverify=True),
    _scenario("m-s-r1-diff-g-then-r2-b-verify-clean-v", [
        _xcompare(G, "round.diff_l15"),
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=2, s="B"),
        _xrelease("B", r=2),
        _xinventory(),
    ], [("dep", "diff.diff_l15", G, 1, None, None), ("value", "verify-clean", "B", 2)], reverify=True),
    *(
        _scenario(f"m-s-r1-combine-g-then-r2-b-suite-{tag}", [
            _xcompare(G, "round.combine"),
            _xf(kind, "side.suite", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=2, s="B"),
            _xrelease("B", r=2),
            _xinventory(),
        ], [("dep", "verdict.combine", G, 1, None, None), ("dep", "suites.run_side", kind, 2, "B", None)],
            reverify=True, rethrow=None if kind == G else 1)
        for tag, kind in (("g", G), ("k", K), ("s", S))
    ),
    _scenario("m-c-r1-combine-g-then-r2-collect-g", [
        _xcompare(G, "round.combine"), _xcollect(G, "B", r=2), _xcomb("PASS", r=2),
    ], [("dep", "verdict.combine", G, 1, None, None), ("dep", "diff.collect_side_findings", G, 2, "B", 1)],
        reverify=True),
    _scenario("m-r-r1-combine-g-then-r2-release-v", [
        _xcompare(G, "round.combine"), _xrelease("B", r=2),
    ], [("dep", "verdict.combine", G, 1, None, None), ("value", "release-false", "B", 2)], reverify=True),
    _scenario("m-m-r1-diff-g-then-r2-combine-g", [
        _xcompare(G, "round.diff_l15"), _xcompare(G, "round.combine", r=2),
    ], [("dep", "diff.diff_l15", G, 1, None, None), ("dep", "verdict.combine", G, 2, None, None)], reverify=True),
    _scenario("m-m-r1-combine-g-then-r2-diff-g", [
        _xcompare(G, "round.combine"), _xcompare(G, "round.diff_l15", r=2),
    ], [("dep", "verdict.combine", G, 1, None, None), ("dep", "diff.diff_l15", G, 2, None, None)], reverify=True),
    _scenario("m-f-combine-g-then-inventory-g", [
        _xcompare(G, "round.combine"), _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
    ], [("dep", "verdict.combine", G, 1, None, None), ("dep", "inventory.output_files", G, None, None, None)]),
    _scenario("f-f-inventory-g-then-report-g", [
        _xcomb("PASS"), _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
        _xreport(G, "build", 1),
    ], [("dep", "inventory.output_files", G, None, None, None), ("dep", "report.build", G, None, None, None)]),
    _scenario("f-f-report-g-then-reduce-g", [
        _xcomb("PASS"), _xreport(G, "build", 1),
        _xf(G, "run.result_reduce", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", attempt=2),
    ], [("dep", "report.build", G, None, None, None), ("dep", "runner.final_result", G, None, None, 2)]),
    # §8.3 K/S→V、V→K/S（F／N 各一）
    *(
        _scenario(f"c-r-collect-k-then-verifier-false-{prestate}", [
            _xcollect(K, "B"), *(["B_FINDINGS"] if prestate == "F" else []), _xrelease("B"),
        ], [("dep", "diff.collect_side_findings", K, 1, "B", 1), ("value", "release-false", "B", 1)],
            prestate=prestate, rethrow=0)
        for prestate in ("N", "F")
    ),
    *(
        _scenario(f"r-r-snapshot-k-then-cleanup-v-{prestate}", [
            *(["B_FINDINGS"] if prestate == "F" else []),
            _xf(K, "side.snapshot", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
            _xrelease("B", cause="FAULT"),
            _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B"),
        ], [("dep", "release.snapshot_from_endpoints", K, 1, "B", None), ("value", "cleanup", "B", 1)],
            prestate=prestate, rethrow=0)
        for prestate in ("N", "F")
    ),
    *(
        _scenario(f"r-r-cleanup-s-then-post-tree-v-{prestate}", [
            *(["B_FINDINGS"] if prestate == "F" else []),
            _xf(S, "side.cleanup", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
            _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B", kind="derived",
                cause="FAULT"),
            _xv("side.post_bundle_tree", "HARNESS_MANIFEST_DRIFT", r=1, s="B"),
        ], [("dep", "dut.cleanup_instance", S, 1, "B", None), ("value", "post-tree", "B", 1)],
            prestate=prestate, rethrow=0)
        for prestate in ("N", "F")
    ),
    *(
        _scenario(f"s-c-identity-v-then-unverified-collect-{tag}", [
            _xv("side.verify_identity", "HARNESS_ARTIFACT_MISMATCH", r=1, s="B"),
            _xcollect(kind, "B"),
        ], [("value", "verify-identity", "B", 1), ("dep", "diff.collect_side_findings", kind, 1, "B", 1)],
            prestate="F", rethrow=1)
        for tag, kind in (("k", K), ("s", S))
    ),
)

# §5／§3.4：T6 自有收尾運算的多重故障（每段各自保護、有界重做、共同出口修補）
_FINISH_PATH_SCENARIOS = (
    _scenario("finish-inventory-candidate-emission-k", [
        "B_FINDINGS", _xcomb("FAIL"),
        _xf(K, "run.common_exit", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
        # 第 16 輪不變式 10：注入前已保存的列冊違規不得消失，入冊被中斷時由已保存值補發觀察事件。
        _xinventory(),
        _xinventory(cause="FAULT"),
    ], [("value", "inventory", None, None), ("t6", "emit", "run.output_inventory", K, None, None)],
        prestate="F", rethrow=1),
    # 第 20 輪（D3）：改名前為 ...-then-abandoned；兩次失敗後第三次執行該段，應有的 value 事件存在。
    _scenario("finish-stage-fails-twice-then-abandoned", [
        _xf(K, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xf(S, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A",
            attempt=2),
        _xv("side.release_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A"),
    ], [("value", "release-false", "A", 1), ("t6", "emit", "side.release_result", S, 1, "A"),
        ("t6", "emit", "side.release_result", K, 1, "A")], rethrow=2),
)

# §8.4 三事件代表格（含已知更正：collect K→G→cleanup V 為 COMPARATOR_ERROR，重拋 K）
_TRIPLE_SCENARIOS = (
    _scenario("t1-boot-g-frozen-v-inventory-g", [
        _xf(G, "run.boot_ticks", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "run_only"),
        _xv("run.verify_frozen", "HARNESS_CASE_SET_INCOMPLETE", use="run_only"),
        _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
    ], [("dep", "release.boot_ticks", G, None, None, None), ("value", "global-frozen", None, None),
        ("dep", "inventory.output_files", G, None, None, None)]),
    _scenario("t1-collect-g-recovered-normal-round-report-g", [
        _xcollect(G, "A"), _xcomb("PASS"), _xreport(G, "build", 1),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("dep", "report.build", G, None, None, None)]),
    *(
        _scenario(f"t2-collect-{first_tag}-{second_tag}-cleanup-v", [
            _xcollect(first, "A"), _xcollect(second, "A", attempt=2),
            _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A"),
        ], [("dep", "diff.collect_side_findings", first, 1, "A", 1),
            ("dep", "diff.collect_side_findings", second, 1, "A", 2), ("value", "cleanup", "A", 1)],
            rethrow=0 if first != G else (1 if second != G else None))
        for first_tag, first, second_tag, second in (("g", G, "g", G), ("k", K, "g", G), ("g", G, "s", S))
    ),
    *(
        _scenario(f"t2-f-collect-{tag}-recovered-cleanup-v", [
            _xcollect(kind, "B"), "B_FINDINGS", _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B"),
        ], [("dep", "diff.collect_side_findings", kind, 1, "B", 1), ("value", "cleanup", "B", 1)],
            prestate="F", rethrow=None if kind == G else 0)
        for tag, kind in (("g", G), ("k", K))
    ),
    _scenario("t3-fail-k-release-v", [
        "B_FINDINGS",
        _xf(K, "side.snapshot", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
        _xrelease("B", cause="FAULT"),
    ], [("dep", "release.snapshot_from_endpoints", K, 1, "B", None)], prestate="F", rethrow=0),
    _scenario("t3-fail-k-cleanup-v", [
        "B_FINDINGS",
        _xf(K, "side.verify_released", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
        _xrelease("B", cause="FAULT"),
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B"),
    ], [("dep", "release.verify_released", K, 1, "B", None), ("value", "cleanup", "B", 1)], prestate="F", rethrow=0),
    _scenario("t3-suite-infra-fail-k", [
        _xv("side.suite_status", "HARNESS_SUITE_INFRA_ERROR", r=1, s="B"),
        "B_FINDINGS",
        _xf(K, "side.cleanup", "HARNESS_RELEASE_UNCONFIRMED", "block_sides", "round_abort", r=1, s="B"),
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B", kind="derived", cause="FAULT"),
    ], [("value", "suite-status", "B", 1), ("dep", "dut.cleanup_instance", K, 1, "B", None)], prestate="F", rethrow=1),
    _scenario("t4-k-inventory-g-report-s", [
        _xcollect(K, "A"),
        _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
        _xreport(S, "build", 1),
    ], [("dep", "diff.collect_side_findings", K, 1, "A", 1), ("dep", "inventory.output_files", G, None, None, None),
        ("dep", "report.build", S, None, None, None)], rethrow=0),
    _scenario("t4-f-k-inventory-g-report-s", [
        _xcollect(K, "B"), "B_FINDINGS",
        _xf(G, "run.output_inventory", "HARNESS_SUITE_INFRA_ERROR", "none", "run_only"),
        _xreport(S, "build", 1),
    ], [("dep", "diff.collect_side_findings", K, 1, "B", 1), ("dep", "inventory.output_files", G, None, None, None),
        ("dep", "report.build", S, None, None, None)], prestate="F", rethrow=0),
    *(
        _scenario(f"t5-r1-{base}-r2-b-command-k-r2-cleanup-v", [
            *(["B_FINDINGS"] if base == "fail" else []),
            _xcomb("FAIL" if base == "fail" else "PASS"),
            _xf(K, "side.suite", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=2, s="B"),
            _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=2, s="B"),
        ], [("cmd", "B", 2, K), ("value", "cleanup", "B", 2)], reverify=True, rethrow=0,
            b_fail_rounds=(1,) if base == "fail" else ())
        for base in ("fail", "pass")
    ),
)

# §8.5 同級 reason 專測（其餘第二輪不對稱格見 _SECOND_ROUND_RULES）
_SECOND_ROUND_REASON_SCENARIOS = (
    _scenario("r1-collect-g-then-r2-release-v", [
        _xcollect(G, "A"), _xcomb("PASS"), _xrelease("B", r=2),
    ], [("dep", "diff.collect_side_findings", G, 1, "A", 1), ("value", "release-false", "B", 2)], reverify=True),
    _scenario("r1-pass-r2-b-fail-r2-a-abort", [
        _xcomb("PASS"), "B_FINDINGS_R2",
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=2, s="A"), _xrelease("A", r=2), _xinventory(),
    ], [("value", "verify-clean", "A", 2)], reverify=True, b_fail_rounds=(2,)),
    _scenario("r1-fail-r2-fail-with-abort", [
        "B_FINDINGS", _xcomb("FAIL"), "B_FINDINGS_R2",
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=2, s="A"), _xrelease("A", r=2), _xinventory(),
    ], [("value", "verify-clean", "A", 2)], reverify=True, b_fail_rounds=(1, 2)),
    _scenario("r1-baseline-invalid-r2-infra", [
        _xcomb("BASELINE_INVALID", reason="HARNESS_BASELINE_INVALID"),
        _xv("side.verify_clean", "HARNESS_DUT_NOT_CLEAN", r=2, s="B"), _xrelease("B", r=2), _xinventory(),
    ], [("a-fail", 1), ("value", "verify-clean", "B", 2)], reverify=True),
    _scenario("r1-pass-r2-pass-run-finish-g", [
        _xcomb("PASS"), _xcomb("PASS", r=2), _xreport(G, "build", 1),
    ], [("dep", "report.build", G, None, None, None)], reverify=True),
)


def _expand_rows(rows, env):
    """把 "B_FINDINGS"（第 1 輪 B 的已驗證來源）／"FAULT"（第一個故障列）佔位換成實際列。"""
    expanded = []
    fault_index = None
    for row in rows:
        if row == "B_FINDINGS":
            expanded.extend(_xfind("side.collect_findings", "B") for _source in env.failure_sources("B", 1))
            continue
        if row == "B_FINDINGS_R2":
            expanded.extend(_xfind("side.collect_findings", "B", r=2) for _source in env.failure_sources("B", 2))
            continue
        row = dict(row)
        if isinstance(row.get("order"), tuple) and row["order"][0] == "FINDINGS":
            row["order"] = (len(env.failure_sources("B", 1)), row["order"][1])
        if row["kind"] == "exception" and fault_index is None:
            fault_index = len(expanded) + 1
        if row.get("cause") == "FAULT":
            row["cause"] = fault_index
        expanded.append(row)
    return expanded


def _apply_return_retry_rows(rows, injections):
    """手寫 oracle 省略 K/S 重試成功後不成立的 cleanup／inventory 衍生違規列。"""
    cleanup_retried = any(
        spec[0] == "dep" and spec[1] == "dut.cleanup_instance" and spec[2] in {K, S}
        for spec in injections
    )
    inventory_retried = any(
        spec[0] == "dep" and spec[1] in {"inventory.output_files", "runner.required_output_paths"}
        and spec[2] in {K, S} for spec in injections
    )
    return [
        row for row in rows
        if not (cleanup_retried and row["point"] == "side.cleanup_result" and row["kind"] == "derived")
        and not (inventory_retried and row["point"] == "run.output_inventory_incomplete"
                 and row["kind"] == "derived")
    ]


@pytest.mark.parametrize("scenario", [*_SECTION_PAIR_SCENARIOS, *_FINISH_PATH_SCENARIOS, *_TRIPLE_SCENARIOS,
                                      *_SECOND_ROUND_REASON_SCENARIOS])
def test_multi_event_cells_match_handwritten_oracle(tmp_path, monkeypatch, scenario):
    """§8.3 雙事件、§8.4 三事件與 §8.5 同級 reason 專測；每格完整候選序列＋decision＋原物件＋I9。

    區段對（P 前置、S 側別本體、C 收集、R 釋放、M 比較、F 收尾）兩種順序的可達性：
    - P→P（boot→frozen、context→boot）、P→F 可達；P→S/C/R/M 不可達（前置故障一律 block_sides，不啟動側別）；
      S/C/R/M/F→P 不可達（前置在任何側別之前）。
    - S→S（suite V→identity G）可達；逆序不可達（同側 identity 在 suite 之後，跨側被 block_sides 擋下）。
    - S→C 與 C→S（A 收集 G 不停止，B 側別本體再故障）都可達。S→R 可達（A2、suite V→release V）；
      R→S 不可達（釋放故障 block_sides，不啟動下一側）。
    - C→C 兩種順序都可達（第 1 輪 A→B；第 2 輪 B→A）。C→R 可達；R→C 不可達（同側收集在釋放之前，跨側被擋）。
    - C→M、M→C（第 1 輪比較 G 後第 2 輪收集）可達；C→F 可達，F→C 不可達（收尾在最後）。
    - R→R（release V→post-tree V、cleanup V→post-tree V、K→K′、S→K）可達；R→M 不可達（釋放故障阻擋比較），
      M→R（第 1 輪比較 G、第 2 輪釋放）可達；R→F 可達，F→R 不可達。
    - M→M 兩種順序（r1 diff→r2 combine、r1 combine→r2 diff）可達；M→S（r1 比較 G→r2 側別）可達。
    - F→F：列冊 G→報告 G，以及報告第 1 次 G→第 2 次結果投影 G（逆序）都可達。
    §8.3 不可達逆序：boot G→frozen V 的逆序（frozen 在 boot 之後，改以 context G→boot G 的逆原因代表）；
    collect G→release V 的逆序（同側收集先於釋放，釋放 block_sides）；V→V 的「真接點逆序」不可達，以
    suite code／後續值對調原因代表（設計 §8.3 V→V 列）。§8.4 第 2 項依裁決更正：K→G→cleanup V 為
    COMPARATOR_ERROR、重拋 K。
    """
    _run_scenario(tmp_path, monkeypatch, scenario)


def _run_scenario(tmp_path, monkeypatch, scenario):
    if scenario["b_fail_rounds"] is not None:
        env = _env(tmp_path, reverify=scenario["reverify"], b_product_fail_rounds=scenario["b_fail_rounds"])
    else:
        env = _prestate_env(tmp_path, monkeypatch, scenario["prestate"], reverify=scenario["reverify"])
    captured = _capture_run_state(monkeypatch)
    injected = [_install_scenario_injection(monkeypatch, env, spec) for spec in scenario["injections"]]
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    expected_raise = injected[scenario["rethrow"]][0] if scenario["rethrow"] is not None else None
    if expected_raise is None and not scenario["no_report"]:
        result = _run(tmp_path, env)
    else:
        with pytest.raises(BaseException) as excinfo:
            _run(tmp_path, env)
        if expected_raise is not None:
            assert excinfo.value is expected_raise
        else:
            assert type(excinfo.value) is RuntimeError
        result = None
    for _exception, state in injected:
        assert state["injected"], scenario["injections"]
    planned = _TWO if scenario["reverify"] else _ONE
    expected_rows = _apply_return_retry_rows(
        _expand_rows(scenario["rows"], env), scenario["injections"],
    )
    expected = _oracle_rows(expected_rows)
    journal = captured["state"].journal.events
    if scenario["no_report"]:
        assert not (tmp_path / "out" / "ab-report.json").exists()
        _assert_run_journal_matches_oracle(journal, expected, planned)
    else:
        report = _read_out_report(tmp_path)
        _assert_public_events_match_oracle(report, expected, planned)
        assert result is None or (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])
    _assert_owned_instances_finished(journal, created, cleaned)
    return env


_REPORT_STAGES = ("build", "dumps", "write")
_REPORT_ALIASES = {"build": "report.build", "dumps": "report.dumps", "write": "report.atomic_write"}
_REPORT_POINTS = {"build": "run.report_build", "dumps": "run.report_dumps", "write": "run.report_atomic_write"}


def _report_attempt_cases():
    cases = []
    for first_stage in _REPORT_STAGES:
        for second_stage in _REPORT_STAGES:
            for first in (G, K, S):
                seconds = (G, K, S) if first_stage == second_stage else (G,)
                for second in seconds:
                    cases.append(pytest.param(first_stage, first, second_stage, second,
                                              id=f"{first_stage}-{first}-then-{second_stage}-{second}"))
    return cases


@pytest.mark.parametrize(("first_stage", "first", "second_stage", "second"), _report_attempt_cases())
def test_report_second_attempt_failures_match_journal_oracle(
    tmp_path, monkeypatch, first_stage, first, second_stage, second,
):
    """報告組裝／序列化／寫入第 2 次失敗（必須先有第 1 次失敗才可達）：無報告出口以 journal 精確比對。

    同階段 G／K／S × G／K／S 全組合（含 G→K、K→G、G→S、S→G、K→K′）；跨階段以第 1 次任一型別 × 第 2 次 G
    覆蓋 report_point 重設。有非一般例外時重拋最早原物件，否則拋帶診斷的 RuntimeError。
    """
    env = _env(tmp_path)
    captured = _capture_run_state(monkeypatch)
    first_exception, _ = _differential_exception(first)
    second_exception, _ = _differential_exception(second)
    _inject_exception_at(monkeypatch, env, _REPORT_ALIASES[first_stage], first_exception, attempt_number=1)
    _inject_exception_at(monkeypatch, env, _REPORT_ALIASES[second_stage], second_exception, attempt_number=2)
    expected_raise = first_exception if first != G else (second_exception if second != G else None)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    if expected_raise is not None:
        assert excinfo.value is expected_raise
    else:
        assert type(excinfo.value) is RuntimeError
        assert excinfo.value.__cause__ is second_exception
    assert not (tmp_path / "out" / "ab-report.json").exists()
    expected = _oracle_rows([
        _xcomb("PASS"),
        _xf(first, _REPORT_POINTS[first_stage], "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", attempt=1),
        _xf(second, _REPORT_POINTS[second_stage], "HARNESS_SUITE_INFRA_ERROR", "none", "run_only", attempt=2),
    ])
    _assert_run_journal_matches_oracle(captured["state"].journal.events, expected, _ONE)


# §8.5 第二輪不對稱：兩種第一輪基底（PASS、已成立 FAIL）× r2-B 與 r2-A × 側前、suite 入口、真命令中途、
# 收集重試、release／cleanup、回傳邊界，另加 r2 比較 G／K／S。第一輪逐接點矩陣在 _DIFFERENTIAL_SINGLE_RULES。
_SECOND_ROUND_RULE_IDS = (
    "side-frozen", "suite-entry", "collect-findings-attempt-1", "release-verifier", "cleanup",
    "side-return-boundary",
)


def _second_round_cases():
    rules = {rule["id"]: rule for rule in _DIFFERENTIAL_SINGLE_RULES}
    cases = []
    for rule_id in _SECOND_ROUND_RULE_IDS:
        for side in ("B", "A"):
            for base in ("pass", "fail"):
                for kind in (G, K, S):
                    cases.append(pytest.param({**rules[rule_id], "round": 2, "side": side}, base, kind,
                                              id=f"{rule_id}-r2-{side}-{base}-{kind}"))
    for side in ("B", "A"):
        for base in ("pass", "fail"):
            for kind in (K, S):
                cases.append(pytest.param({"id": "suite-command", "point": "side.suite", "round": 2, "side": side,
                                           "phase": "side_command"}, base, kind,
                                          id=f"suite-command-r2-{side}-{base}-{kind}"))
    for base in ("pass", "fail"):
        for kind in (G, K, S):
            cases.append(pytest.param({**rules["compare-combine"], "round": 2, "side": None}, base, kind,
                                      id=f"compare-combine-r2-{base}-{kind}"))
    return cases


@pytest.mark.parametrize(("rule", "base", "kind"), _second_round_cases())
def test_second_round_asymmetric_cells_match_handwritten_oracle(tmp_path, monkeypatch, rule, base, kind):
    """§8.5：第二輪 B→A 順序下，同一狀態機在 r2-B、r2-A 的分派與第一輪相同；較晚的輪不改變較早 FAIL 的 reason。"""
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(1,) if base == "fail" else ())
    captured = _capture_run_state(monkeypatch)
    injected, exception_type = _differential_exception(kind)
    if rule["id"] == "suite-command":
        state = {"injected": False}

        def interrupt(phase, argv, call_env, side, round_, run_index):
            if side == rule["side"] and round_ == 2 and not state["injected"]:
                state["injected"] = True
                raise injected

        env.functest.after_run_files_before_root_report = interrupt
    else:
        state = _inject_exception_at(monkeypatch, env, rule["inject"], injected, round_number=2,
                                     side_label=rule["side"], attempt_number=rule["attempt"])
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    result = None
    if isinstance(injected, Exception):
        result = _run(tmp_path, env)
    else:
        with pytest.raises(BaseException) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
    assert state["injected"]
    report = _read_out_report(tmp_path)

    rows = [*(_xfind("side.collect_findings", "B") for _source in env.failure_sources("B", 1))]
    rows.append(_xcomb("FAIL" if base == "fail" else "PASS"))
    side = rule["side"]
    if rule["id"] == "suite-command":
        # 真 func-test 命令中途 K/S：T5B finally 已寫 endpoints，釋放與清理照常成功（§3.6 第 2 列）。
        rows.append(_xf(kind, "side.suite", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=2, s=side))
    elif rule["phase"].startswith("compare:"):
        rows.append(_xcompare(kind, "round.combine", r=2))
    else:
        fault = _xf(kind, rule["point"], rule["reason"], rule["stop"], rule["use"], r=2, s=side, attempt=rule["attempt"])
        rows.append(fault)
        fault_index = len(rows)
        for derived in rule["derived"]:
            if derived == "cleanup_error" and rule["point"] == "side.cleanup" and kind in {K, S}:
                continue
            if derived == "release_value":
                rows.append(_xrelease(side, r=2))
            elif derived == "release_error":
                rows.append(_xrelease(side, r=2, cause=fault_index))
            elif derived == "cleanup_error":
                rows.append(_xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=2, s=side, kind="derived",
                                cause=fault_index))
        if rule["missing_endpoints"]:
            rows.append(_xinventory())
        if rule["phase"] == "side_collect" and kind == G:
            rows.append(_xcomb("PASS", r=2))
    _assert_public_events_match_oracle(report, _oracle_rows(rows), _TWO)
    assert any(event["round"] == 2 and event["exception_type"] == exception_type for event in report["events"])
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)
    r2_a_ran = any(item["label"] == "A" and item["round"] == 2 for item in report["sides"])
    assert r2_a_ran == (side == "A" or (rule["phase"] in {"side_collect"} and kind == G)
                        or rule["phase"].startswith("compare:"))
    # R18-08：側別順序是執行順序（第二輪 B 先於 A），報告 sides 與 AbRunResult.sides 都一樣。
    expected_order = [(1, "A"), (1, "B"), (2, "B")] + ([(2, "A")] if r2_a_ran else [])
    assert [(item["round"], item["label"]) for item in report["sides"]] == expected_order, report["sides"]
    if result is not None:
        assert [(item.round, item.label) for item in result.sides] == expected_order, result.sides


# ---- 第 11 輪測試缺口（R11-04）：第二輪 B 已成立 FAIL 後的 A 側前、reason_use 可觀察性 ----------

_R2_A_PREFLIGHT_RULE_IDS = (
    "side-start-time", "side-frozen", "side-pre-bundle-tree", "side-pre-runtime-tree", "fresh-instance",
    "fresh-instance-observation", "verify-clean", "suite-entry", "verify-identity",
)


def _second_round_a_preflight_cases():
    rules = {rule["id"]: rule for rule in _DIFFERENTIAL_SINGLE_RULES}
    return [pytest.param({**rules[rule_id], "round": 2, "side": "A", "prestate": "r1N-r2Fb"}, kind,
                         id=f"{rule_id}-r2-A-{kind}")
            for rule_id in _R2_A_PREFLIGHT_RULE_IDS for kind in (G, K, S)]


def _second_round_a_preflight_rows(rule, kind, r2_sources):
    """前置狀態（明列）：第一輪 PASS（N）；第二輪 B→A，B 以真實逐案 FAIL 完成收集並已成立 FAIL
    （已驗證，不是只存在磁碟）。之後 A 的側前／身分接點故障；FAIL 勝出輪是第 2 輪，reason 取該輪最早
    abort，所以這些格的 reason_use 可觀察（R11-04(a)）。"""
    rows = [_xcomb("PASS")]
    rows.extend(_xfind("side.collect_findings", "B", r=2) for _source in r2_sources)
    fault = _xf(kind, rule["point"], rule["reason"], rule["stop"], rule["use"], r=2, s="A", attempt=rule["attempt"])
    rows.append(fault)
    for derived in rule["derived"]:
        if derived == "release_value":
            rows.append(_xrelease("A", r=2))
    if rule["missing_endpoints"]:
        rows.append(_xinventory())
    return rows


@pytest.mark.parametrize(("rule", "kind"), _second_round_a_preflight_cases())
def test_second_round_a_side_preflight_after_established_b_fail(tmp_path, monkeypatch, rule, kind):
    """R11-04(a)：第二輪順序 B→A；B 已成立可信 FAIL 之後，A 每個可達的側前接點與 identity 接點 G／K／S。

    「僅磁碟存在、未驗證」的 B FAIL 不可達本表：B 身分未驗證會 block_sides，A 不會啟動。
    """
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(2,))
    captured = _capture_run_state(monkeypatch)
    injected, exception_type = _differential_exception(kind)
    if rule["mode"] == "observation":
        state = _inject_t6_fault(monkeypatch, "observation", rule["inject"], injected, round_number=2,
                                 side_label="A")
    else:
        state = _inject_exception_at(monkeypatch, env, rule["inject"], injected, round_number=2, side_label="A",
                                     attempt_number=rule["attempt"])
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    _run_expecting(tmp_path, env, injected)
    assert state["injected"]
    report = _read_out_report(tmp_path)
    rows = _second_round_a_preflight_rows(rule, kind, env.failure_sources("B", 2))
    assert env.failure_sources("B", 2)
    expected = _assert_public_events_match_oracle(report, _oracle_rows(rows), _TWO)
    assert expected[0] == "FAIL"
    lost = (rule["inject"], "A", 2) if rule["mode"] == "observation" else None
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned, lost_observation=lost)


_USE_FLIPS = {"run_only": ("round_abort", "round_comparator"), "round_abort": ("run_only",),
              "round_comparator": ("run_only",)}
_UNOBSERVABLE_REASONS = (
    "run 層（round=None，依 I5b 不參與 FAIL 輪原因）",
    "該輪沒有 FAIL",
    "FAIL 勝出輪是其他輪",
    "同輪已有更早的 abort",
    "同輪有 abort（比較器原因被 abort 優先取代）",
)


def _use_observability(rows, index):
    """把第 index 列的 reason_use 換成其他類別，看獨立 oracle 的 decision 是否改變。

    回傳 (可觀察, 不可觀察的理由)。理由只能是 _UNOBSERVABLE_REASONS 之一；其他情況回「未分類」讓測試失敗。
    """
    row = rows[index]
    base = expected_decision(rows)
    for alternative in _USE_FLIPS.get(row["use"], ()):
        flipped = [dict(item) for item in rows]
        flipped[index]["use"] = alternative
        if expected_decision(flipped) != base:
            return True, None
    if row["round"] is None:
        return False, _UNOBSERVABLE_REASONS[0]
    fails = [item for item in rows if item["verdict"] == "FAIL"]
    same_round = [item for item in rows if item["round"] == row["round"]]
    if not any(item["round"] == row["round"] for item in fails):
        return False, (_UNOBSERVABLE_REASONS[1] if not fails else _UNOBSERVABLE_REASONS[2])
    if min(fails, key=lambda item: item["seq"])["round"] != row["round"]:
        return False, _UNOBSERVABLE_REASONS[2]
    if any(item["use"] == "round_abort" and item["seq"] < row["seq"] for item in same_round):
        return False, _UNOBSERVABLE_REASONS[3]
    if row["use"] == "round_comparator" and any(item["use"] == "round_abort" for item in same_round):
        return False, _UNOBSERVABLE_REASONS[4]
    return False, "未分類"


# 結構上整條規則都不可觀察 reason_use 的列（明列理由；其通過不算證明）。同一接點的 use 由其他列證明。
_UNOBSERVABLE_RULES = {
    ("single", "collect-findings-attempt-2-after-k"):
        "前置 attempt 1 的 K 是同輪更早的 abort，FAIL reason 恆為 ABORTED；attempt 2 的 G 由 after-g 列證明",
}


class _OneSourceEnv:
    """可觀察性檢查用：每個 FAIL 前置只放一筆來源（與 fixture 相同的筆數），不跑 run_ab。"""

    def failure_sources(self, side, round):
        return [{"side": side, "round": round}]


def _reason_use_cells():
    """列出每一格中「宣告 reason_use 的列」（故障、V 值），供可觀察性分類。"""
    stub = _OneSourceEnv()
    cells = []
    for rule in _differential_rule_cases():
        for kind in (G, K, S):
            rows = _rule_expected_candidates(rule, kind, prestate=rule["prestate"],
                                             failure_sources=[{}] if rule["prestate"] == "F" else [])
            for index, row in enumerate(rows):
                if row["kind"] == "exception" and row["point"] == rule["point"]:
                    cells.append(("single", rule["base_id"], f"{rule['id']}[{kind}]", rows, index))
    for rule_id, sides, prestates, phase, value_rows in _VALUE_RULES:
        for side in sides:
            for prestate in prestates[side]:
                rows = _value_expected_rows(side, prestate, phase, value_rows,
                                            [{}] if prestate == "F" else [])
                for index, row in enumerate(rows):
                    if row["kind"] in {"value", "decision"} and row["use"] in _USE_FLIPS:
                        cells.append(("value", rule_id, f"{rule_id}-{side}-{prestate}", rows, index))
    for param in _second_round_a_preflight_cases():
        rule, kind = param.values
        rows = _oracle_rows(_second_round_a_preflight_rows(rule, kind, [{}]))
        index = next(i for i, row in enumerate(rows) if row["kind"] == "exception")
        cells.append(("r2-a", rule["id"], f"{param.id}", rows, index))
    for param in [*_SECTION_PAIR_SCENARIOS, *_FINISH_PATH_SCENARIOS, *_TRIPLE_SCENARIOS,
                  *_SECOND_ROUND_REASON_SCENARIOS]:
        rows = _oracle_rows(_expand_rows(param.values[0]["rows"], stub))
        for index, row in enumerate(rows):
            if row["kind"] in {"exception", "value"} and row["use"] in _USE_FLIPS:
                cells.append(("multi", param.id, param.id, rows, index))
    return cells


def test_reason_use_observability_is_explicit_for_every_cell():
    """R11-04(b)：reason_use 不是公開欄位，只能從 FAIL reason／reason_seq 觀察。

    對每一格中宣告 reason_use 的列（單點故障列、V 值列、第二輪 A 側前故障列、多事件格的故障與值列），
    以獨立 oracle 把該列的 reason_use 換成其他類別：decision 改變者為「可觀察」，其通過才算證明；
    其餘必須落在 _UNOBSERVABLE_REASONS 的明列理由（run 層、該輪沒有 FAIL、FAIL 勝出輪是其他輪、
    同輪已有更早 abort、比較器原因被 abort 取代），不得拿它們的通過當作 reason_use 的證明。
    另要求：每一條使用輪內 reason_use 的規則至少有一格可觀察。
    """
    cells = _reason_use_cells()
    unclassified = []
    observable_rules = set()
    round_scoped_rules = set()
    counts = {"observable": 0, **{reason: 0 for reason in _UNOBSERVABLE_REASONS}}
    for family, rule_id, cell_id, rows, index in cells:
        observable, reason = _use_observability(rows, index)
        if observable:
            counts["observable"] += 1
            observable_rules.add((family if family != "r2-a" else "single", rule_id))
        elif reason in counts:
            counts[reason] += 1
        else:
            unclassified.append((cell_id, rows[index]["point"]))
        if family in {"single", "r2-a", "value"} and rows[index]["round"] is not None:
            round_scoped_rules.add((family if family != "r2-a" else "single", rule_id))
    assert not unclassified, unclassified
    missing = sorted(round_scoped_rules - observable_rules - set(_UNOBSERVABLE_RULES))
    assert not (set(_UNOBSERVABLE_RULES) & observable_rules), "明列為不可觀察的規則其實可觀察，請移出清單"
    assert not missing, f"這些規則沒有任何一格能觀察 reason_use：{missing}"
    assert counts["observable"] > 0
    test_reason_use_observability_is_explicit_for_every_cell.counts = counts


# ---- 第 11 輪裁決實作（2026-12-03「T6-1 第 11 輪」）：可信基底、原始中斷清單、先入冊後登記來源 ----


def _xbackfill(kind, point, *, r=None, s=None, attempt=1, order):
    """共同出口補記的事件（kind=exception_backfill）；order 是以「預期候選位置」表示的原始發生順序：
    (在它之前的候選數, 1 + 原始中斷清單位置)，使獨立 oracle 依原始順序而不是補記的 seq 判定。"""
    row = _xf(kind, point, "HARNESS_SUITE_INFRA_ERROR", "stop_run", "round_abort" if r is not None else "run_only",
              r=r, s=s, attempt=attempt)
    row["kind"] = "exception_backfill"
    row["order"] = order
    return row


_FINDING_KINDS = {"finding", "finding_backfill"}


def _fail_source_events(report):
    """FAIL 來源事件：正常入冊（finding）與補登路徑新入冊（finding_backfill），判定地位相同。"""
    return [event for event in report["events"] if event["verdict"] == "FAIL" and event["kind"] in _FINDING_KINDS]


def _assert_sources_backed_by_fail_events(report):
    """報告自洽：每個來源（product_failures 一列、safety_findings 一列）恰好一筆 FAIL 來源事件
    （finding 或 finding_backfill），不缺、不重複。回傳這些事件，供呼叫端再斷言 kind。"""
    findings = _fail_source_events(report)
    sources = len(report["product_failures"]) + len(report["safety_findings"])
    assert len(findings) == sources, (sources, findings)
    return findings


def _r11_01_env(tmp_path, monkeypatch, scenario):
    """R11-01 的五個情境，全部用真實 func-test 檔、真實 parser 與真實 T7。"""
    from tools.stage3 import dut_state

    if scenario in {"side-product", "t7-b"}:
        env = _env(tmp_path, b_product_fail_rounds=(1,))
    else:
        env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    if scenario in {"side-safety", "diff-safety"}:
        env.functest.set(case_id, side="B", invariants=(("zero_tx_on_reject", "FAIL"),))
    if scenario == "a-cross":
        _add_extra_cli_call(env, side_label="A", case_id=case_id)
    if scenario in {"diff-safety", "t7-b"}:
        for attempt in (1, 2):
            _inject_exception_at(monkeypatch, env, "diff.collect_side_findings", RuntimeError(_SECRET_MESSAGE),
                                 round_number=1, side_label="B", attempt_number=attempt)
    if scenario in {"side-product", "side-safety"}:
        # terra 的重現：之後再讓 B cleanup 回非空違規（後續收尾故障）。
        _value_at(monkeypatch, dut_state, "cleanup_instance", (1, "B", "side.cleanup", 1), _v_cleanup_leftover)
    return env


_R11_01_POINTS = {
    # 情境：(FAIL 入冊接點, 側, 中斷被誰捕捉的接點)
    "side-product": ("side.collect_findings", "B", "side.collect_findings_projection"),
    "side-safety": ("side.collect_findings", "B", "side.collect_findings_projection"),
    "diff-safety": ("round.diff_l15", "B", "round.projection"),
    "a-cross": ("round.collect_product_failures", "A", "round.collect_product_failures"),
    "t7-b": ("round.collect_product_failures", "B", "round.collect_product_failures"),
}

# 第 11 輪追認條件 (a)：各情境實際提供來源的外部依賴（補登用保存的回傳值，不得重跑）。
_R11_01_DEPENDENCY = {
    "side-product": (ab_diff, "collect_side_findings"),
    "side-safety": (ab_diff, "collect_side_findings"),
    "diff-safety": (ab_diff, "diff_l15"),
    "a-cross": (ab_verdict, "collect_product_failures"),
    "t7-b": (ab_verdict, "collect_product_failures"),
}


def _spy_r11_01_dependency(monkeypatch, scenario):
    """計數情境依賴的外部呼叫（單側收集只計 B 側第 1 輪）；不改變回傳值與例外。"""
    module, name = _R11_01_DEPENDENCY[scenario]
    original = getattr(module, name)
    calls = []

    def spy(*args, **kwargs):
        if name != "collect_side_findings" or (kwargs.get("side"), kwargs.get("round")) == ("b", 1):
            calls.append(name)
        return original(*args, **kwargs)

    monkeypatch.setattr(module, name, spy)
    return calls


def _r11_01_rows(scenario, timing, kind):
    point, side, catcher = _R11_01_POINTS[scenario]
    rows = []
    if scenario in {"diff-safety", "t7-b"}:
        rows += [_xcollect(G, "B", attempt=1), _xcollect(G, "B", attempt=2)]
    finding = _xfind(point, side)
    if timing == "before":
        # 第 11 輪追認條件：入冊前被打斷的來源由補登路徑新入冊，kind=finding_backfill（c8fd9fcb 為 finding）。
        finding["kind"] = "finding_backfill"
    catcher_side = "B" if catcher.startswith("side.") else None
    if catcher == "round.projection":
        fault = _xf(kind, catcher, "HARNESS_SUITE_INFRA_ERROR", "block_sides", "run_only", r=1)
    elif catcher == "round.collect_product_failures":
        fault = _xcompare(kind, catcher)
    else:
        fault = _xf(kind, catcher, "HARNESS_COMPARATOR_ERROR", "none", "run_only", r=1, s=catcher_side)
    rows += [finding, fault] if timing == "after" else [fault, finding]
    if scenario in {"side-product", "side-safety"}:
        rows.append(_xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="B"))
    return rows


@pytest.mark.parametrize("kind", [K, S])
@pytest.mark.parametrize("timing", ["before", "after"])
@pytest.mark.parametrize("scenario", sorted(_R11_01_POINTS))
def test_r11_01_trusted_source_survives_interrupt_around_fail_registration(
    tmp_path, monkeypatch, scenario, timing, kind,
):
    """R11-01／第 11 輪裁決結構規則二：可信來源的 FAIL 事件入冊前（before）或入冊後、來源列追加前
    （after）收到 K／S。原物件先進原始中斷清單；修補流程由已保存的來源補登，同一來源不重複入冊；
    最終依 I5b 為 FAIL，reason 是該中斷（K→ABORTED、S→SUITE_INFRA_ERROR）；重拋原物件；報告寫出且自洽。
    五個情境：單側產品 FAIL、單側 safety、diff safety、A 側跨側差異、比較區 T7 列（B）。

    入冊前（timing=before）10 格，第 11 輪追認條件 (a)：補登用保存的回傳值本身，情境的外部依賴
    （collect_side_findings／diff_l15／collect_product_failures）恰呼叫 1 次；補登的 FAIL 事件
    kind=finding_backfill；每個來源恰好一筆 FAIL 事件；重拋的是原始 K／S。

    入冊後（timing=after）10 格，第 11 輪追認條件 (b)：回歸防護（修前已綠）；敏感度證據為變異
    helper-source-before-event（由 test_r11_01_double_interrupt_keeps_report_consistent 抓到，這 10 格
    本身不抓）。每個來源恰好一筆 FAIL 事件且 kind=finding、沒有 finding_backfill；外部依賴恰呼叫 1 次；
    重拋的是原始 K／S。
    """
    env = _r11_01_env(tmp_path, monkeypatch, scenario)
    point, side, _catcher = _R11_01_POINTS[scenario]
    injected, _type = _differential_exception(kind)
    calls = _spy_r11_01_dependency(monkeypatch, scenario)
    state = _inject_t6_fault(monkeypatch, "emit" if timing == "before" else "emit_after", point, injected,
                             round_number=1, side_label=side)
    captured = _capture_run_state(monkeypatch)
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    assert state["injected"]
    assert calls == [_R11_01_DEPENDENCY[scenario][1]], calls
    report = _read_out_report(tmp_path)
    expected = _assert_public_events_match_oracle(report, _oracle_rows(_r11_01_rows(scenario, timing, kind)), _ONE)
    assert expected[:2] == ("FAIL", "HARNESS_ABORTED" if kind == K else "HARNESS_SUITE_INFRA_ERROR")
    findings = _assert_sources_backed_by_fail_events(report)
    assert [event["kind"] for event in findings] == ["finding_backfill" if timing == "before" else "finding"]
    assert [(event["point"], event["side"]) for event in findings] == [(point, side)]
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)


_INTERRUPT_ORDER_SCENARIOS = (
    # R11-05 的錯誤金標更正（裁決）：收尾段捕捉 K，入冊 K 時再被 S 打斷。改前預期只記 S 並重拋 S；
    # 改後預期重拋 K（最早的原物件），K、S 都在報告中（K 由共同出口補記，kind=exception_backfill）。
    _scenario("finish-fault-recording-interrupted-then-common-exit-repairs", [
        _xf(S, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xrelease("A"),
        _xbackfill(K, "side.finish_owned", r=1, s="A", order=(0, 1)),
    ], [("value", "release-false", "A", 1), ("t6", "emit", "side.release_result", K, 1, "A"),
        ("t6", "record", "side.finish_owned", S, 1, "A")], rethrow=1),
    _scenario("finish-k-recording-interrupted-by-k2", [
        _xf(K, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xbackfill(K, "side.finish_owned", r=1, s="A", order=(0, 1)),
    ], [("t6", "observation", "side.release_result", K, 1, "A"), ("t6", "record", "side.finish_owned", K, 1, "A")],
        rethrow=0),
    _scenario("finish-k-recording-interrupted-by-k2-with-b-fail", [
        "B_FINDINGS",
        _xf(K, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="B"),
        _xbackfill(K, "side.finish_owned", r=1, s="B", order=("FINDINGS", 1)),
    ], [("t6", "observation", "side.release_result", K, 1, "B"), ("t6", "record", "side.finish_owned", K, 1, "B")],
        prestate="F", rethrow=0),
    _scenario("finish-s-recording-interrupted-by-k", [
        _xf(K, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xbackfill(S, "side.finish_owned", r=1, s="A", order=(0, 1)),
    ], [("t6", "observation", "side.release_result", S, 1, "A"), ("t6", "record", "side.finish_owned", K, 1, "A")],
        rethrow=0),
    _scenario("dependency-k-recording-interrupted-by-s", [
        _xf(S, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xv("side.cleanup_result", "HARNESS_RELEASE_UNCONFIRMED", r=1, s="A", kind="derived", cause=1),
        _xbackfill(K, "side.cleanup", r=1, s="A", order=(0, 1)),
    ], [("dep", "dut.cleanup_instance", K, 1, "A", None), ("t6", "record", "side.cleanup", S, 1, "A")],
        rethrow=0),
    _scenario("report-k-recording-interrupted-by-k2", [
        _xcomb("PASS"),
        _xbackfill(K, "run.report_build", order=(1, 1)),
        _xbackfill(K, "run.report_build", order=(1, 2)),
    ], [("dep", "report.build", K, None, None, None), ("t6", "record", "run.report_build", K, None, None)],
        rethrow=0),
    _scenario("common-exit-k-recording-interrupted-by-s", [
        _xcomb("PASS"),
        # 第 16 輪不變式 10：注入前已保存的列冊違規不得消失，入冊被中斷時由已保存值補發觀察事件。
        _xinventory(),
        _xv("run.output_inventory_incomplete", "HARNESS_SUITE_INFRA_ERROR", stop="none", use="run_only",
            kind="derived"),
        _xbackfill(K, "run.common_exit", order=(1, 1)),
        _xbackfill(S, "run.common_exit", order=(1, 2)),
    ], [("value", "inventory", None, None), ("t6", "emit", "run.output_inventory", K, None, None),
        ("t6", "record", "run.common_exit", S, None, None)], rethrow=1),
)


@pytest.mark.parametrize("scenario", _INTERRUPT_ORDER_SCENARIOS)
def test_r11_05_first_interrupt_survives_interrupted_recording(tmp_path, monkeypatch, scenario):
    """R11-05／結構規則一：每個會處理 K／S 的 except 第一個敘述就把原物件追加到原始中斷清單；
    原物件的入冊再被 K／S 打斷時，共同出口依清單補記 ``kind="exception_backfill"`` 事件。

    斷言：重拋原始中斷清單中最早的原物件；兩個中斷都在報告 events 中；補記事件可辨認；任何「最早的
    非一般例外」語意（重拋、decision 的勝出與 FAIL reason 事件）都依原始發生順序，而不是補記的 seq。
    報告的公開 events 無法逐一表達補記事件的原始位置（Q5 不新增鍵）：補記事件以 kind 標示、seq 排在
    後面；decision 的 winner_seq／reason_seq 依原始順序指向補記事件，以此看出原始順序。
    涵蓋 K→S（收尾段、依賴邊界、共同出口）、K→K（收尾段、報告 catch）、S→K，以及同輪已有 B FAIL 時
    FAIL reason 取原始較早的 K。
    """
    _run_scenario(tmp_path, monkeypatch, scenario)


def test_r11_05_backfilled_first_interrupt_wins_over_later_recorded_interrupt(tmp_path, monkeypatch):
    """編排者條件 2：K 的入冊被打斷、K′ 正常入冊、K 由共同出口補記之後，發生順序以原始中斷清單為準。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    first = KeyboardInterrupt(_SECRET_MESSAGE)
    second = KeyboardInterrupt("second interrupt")
    _inject_t6_fault(monkeypatch, "observation", "side.release_result", first, round_number=1, side_label="B")
    _inject_t6_fault(monkeypatch, "record", "side.finish_owned", second, round_number=1, side_label="B")
    captured = _capture_run_state(monkeypatch)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is first
    report = _read_out_report(tmp_path)
    journal = captured["state"].journal
    assert [item[0] for item in journal.interrupts] == [first, second]
    by_object = {id(exc): seq for seq, exc in journal.non_general}
    first_event = next(event for event in report["events"] if event["seq"] == by_object[id(first)])
    second_event = next(event for event in report["events"] if event["seq"] == by_object[id(second)])
    assert first_event["kind"] == "exception_backfill" and second_event["kind"] == "exception"
    assert first_event["seq"] > second_event["seq"]
    # FAIL 輪的 reason 事件與 decision 都取原始較早的 K，而不是 seq 較早的 K′。
    assert (report["verdict"], report["reason_code"]) == ("FAIL", "HARNESS_ABORTED")
    assert report["decision"]["reason_seq"] == first_event["seq"]


@pytest.mark.parametrize("scenario", sorted(_R11_01_POINTS))
def test_r11_01_double_interrupt_keeps_report_consistent(tmp_path, monkeypatch, scenario):
    """結構規則二的自洽性：FAIL 事件入冊前收到 K，修補時的補登入冊又收到 S；兩次都沒有入冊 FAIL，
    因此來源列也不得出現（先入冊事件、再登記來源）。重拋 K；K、S 都在報告中。"""
    env = _r11_01_env(tmp_path, monkeypatch, scenario)
    point, side, _catcher = _R11_01_POINTS[scenario]
    first, _ = _differential_exception(K)
    second, _ = _differential_exception(S)
    # 後安裝者先觸發：第 1 次入冊拋 K，修補時的第 2 次入冊拋 S。
    _inject_t6_fault(monkeypatch, "emit", point, second, round_number=1, side_label=side)
    _inject_t6_fault(monkeypatch, "emit", point, first, round_number=1, side_label=side)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is first
    report = _read_out_report(tmp_path)
    _assert_sources_backed_by_fail_events(report)
    types = [event["exception_type"] for event in report["events"] if event["kind"] in {"exception",
                                                                                         "exception_backfill"}]
    assert "KeyboardInterrupt" in types and "SystemExit" in types
    assert report["verdict"] != "PASS"


@pytest.mark.parametrize("target", ["emit-candidate", "register-helper"])
@pytest.mark.parametrize("scenario", sorted(_R11_01_POINTS))
def test_model_outside_safety_net_general_error_in_trusted_base_never_passes(
    tmp_path, monkeypatch, scenario, target,
):
    """模型外的安全網（2026-12-03 第 11 輪裁決第 1 項）：可信基底內的一般例外（G）視為 T6 的 bug，
    不列入故障模型；即使發生，最終也不得判 PASS，且報告要寫出。只斷言這兩件事，不斷言 FAIL 是否保住。
    包含 terra R11-01 的 G 注入情境（FAIL 候選入冊拋 RuntimeError）。"""
    env = _r11_01_env(tmp_path, monkeypatch, scenario)
    point, side, _catcher = _R11_01_POINTS[scenario]
    injected = RuntimeError(_SECRET_MESSAGE)
    if target == "emit-candidate":
        state = _inject_t6_fault(monkeypatch, "emit", point, injected, round_number=1, side_label=side)
    else:
        name = "_register_safety_finding" if scenario in {"side-safety", "diff-safety"} else "_register_product_failure"
        original = getattr(ab_runner, name)
        state = {"injected": False}

        def broken(*args, **kwargs):
            if not state["injected"]:
                state["injected"] = True
                raise injected
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, name, broken)
    result = _run(tmp_path, env)
    assert state["injected"]
    assert (tmp_path / "out" / "ab-report.json").is_file()
    assert result.verdict != "PASS"
    assert _read_out_report(tmp_path)["verdict"] != "PASS"


# ---- 第 11 輪追認條件（2026-12-03「T6-1 第 11 輪追認條件」）：未驗證來源、內部鍵、已知限制界線 ----


@pytest.mark.parametrize("kind", [K, S])
def test_r11_ratified_unverified_side_source_is_not_backfilled(tmp_path, monkeypatch, kind):
    """第 11 輪追認條件 (c) 單側：身分未驗證的 B 在登記未驗證安全來源列時被 K／S 打斷。

    補登路徑確實走到（以 backfill=True 重做登記，且當時身分未驗證），但補登與正常路徑一樣先檢查身分：
    沒有任何 finding／finding_backfill FAIL 事件；已保存的未驗證安全來源列仍是 status="unverified"、
    沒有升格；重拋原始 K／S。敏感度證據：變異 recovery-ignores-verified。
    """
    env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    env.functest.set(case_id, side="B", invariants=(("zero_tx_on_reject", "FAIL"),))
    _value_at(monkeypatch, suites, "verify_run_identity", (1, "B", "side.verify_identity", 1),
              lambda *_a, **_k: ["synthetic identity mismatch"])
    injected, _type = _differential_exception(kind)
    original_append = ab_runner._append_unverified_safety
    appends = []

    def append_unverified(*args, **kwargs):
        appends.append(kwargs.get("side_label"))
        if len(appends) == 1:
            raise injected
        return original_append(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_append_unverified_safety", append_unverified)
    original_register = ab_runner._register_side_findings
    registrations = []

    def register(state, progress, found, report_ref, *, backfill=False):
        registrations.append((progress.label, backfill, progress.identity_verified))
        return original_register(state, progress, found, report_ref, backfill=backfill)

    monkeypatch.setattr(ab_runner, "_register_side_findings", register)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    assert appends[0] == "B"
    assert ("B", True, False) in registrations, registrations
    report = _read_out_report(tmp_path)
    assert _fail_source_events(report) == []
    assert not any(event["kind"] in _FINDING_KINDS for event in report["events"])
    assert (report["product_failures"], report["safety_violations"], report["safety_findings"]) == ([], [], [])
    token = f"B:{case_id}:zero_tx_on_reject"
    rows = [row for row in report["unverified_failures"] if row.get("token") == token]
    assert len(rows) == 1
    assert (rows[0]["status"], rows[0]["kind"], rows[0]["side"], rows[0]["round"]) == (
        "unverified", "safety_violation", "b", 1)
    assert report["verdict"] != "FAIL"


@pytest.mark.parametrize("kind", [K, S])
def test_r11_ratified_unverified_comparison_source_is_not_backfilled(tmp_path, monkeypatch, kind):
    """第 11 輪追認條件 (c) 比較區：both_verified 不成立時被 K／S 打斷。

    正常流程中比較區只在兩側都通過身分驗證後才進入，_recover_round_sources 的 both_verified 檢查是
    防禦性的；本格把傳入比較區的 B SideResult 改成 identity_verified=False 構造此狀態（模型外的不一致
    狀態，只用來確認補登判斷）。B 的單側收集兩次都失敗（G），diff 的安全來源只在比較區出現；K／S 在
    round.combine 的判定入冊時到達。補登判斷確實走到（看見已保存的 diff 安全來源且 both_verified 為
    False），但不補登成 FAIL；重拋原始 K／S。敏感度證據：變異 recovery-ignores-verified。
    """
    env = _r11_01_env(tmp_path, monkeypatch, "diff-safety")
    injected, _type = _differential_exception(kind)
    original_compare = ab_runner._compare_round

    def compare(manifest, progress, sides, *args, **kwargs):
        sides = [replace(side, identity_verified=False) if side.label == "B" else side for side in sides]
        return original_compare(manifest, progress, sides, *args, **kwargs)

    monkeypatch.setattr(ab_runner, "_compare_round", compare)
    original_recover = ab_runner._recover_round_sources
    recoveries = []

    def recover(state, progress):
        diff = progress.diff if isinstance(progress.diff, dict) else {}
        recoveries.append((progress.both_verified, bool(diff.get("safety_violations"))))
        return original_recover(state, progress)

    monkeypatch.setattr(ab_runner, "_recover_round_sources", recover)
    state = _inject_t6_fault(monkeypatch, "emit", "round.combine", injected, round_number=1)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    assert state["injected"]
    assert recoveries == [(False, True)], recoveries
    report = _read_out_report(tmp_path)
    assert _fail_source_events(report) == []
    assert not any(event["kind"] in _FINDING_KINDS for event in report["events"])
    assert (report["product_failures"], report["safety_violations"], report["safety_findings"]) == ([], [], [])
    assert report["verdict"] != "FAIL"


_Q5_EVENT_KEYS = {"seq", "kind", "point", "round", "side", "attempt", "verdict", "reason_code", "stop",
                  "cause_seq", "exception_type", "exit_code"}


def test_r11_ratified_report_events_have_no_internal_keys(tmp_path, monkeypatch):
    """第 11 輪追認條件 (d)：同一份報告同時有 exception_backfill 與 finding_backfill 事件時，讀回序列化後的
    ab-report.json 原文：不含 _order、_reason_use，也沒有任何以 _ 開頭的事件鍵；每個事件的鍵都是 Q5
    允許鍵的子集。補記與補登事件的 seq 是記錄順序，先後由 decision 的 winner_seq／reason_seq 表達。

    情境：B 的 FAIL 事件入冊前收到 K0（補登為 finding_backfill）；之後 B 收尾段的釋放觀測收到 K1，
    K1 的入冊又被 K2 打斷（共同出口補記 K1 為 exception_backfill）。重拋最早的 K0。
    """
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    first = KeyboardInterrupt(_SECRET_MESSAGE)
    finish = KeyboardInterrupt("finish interrupt")
    nested = KeyboardInterrupt("nested interrupt")
    _inject_t6_fault(monkeypatch, "emit", "side.collect_findings", first, round_number=1, side_label="B")
    _inject_t6_fault(monkeypatch, "observation", "side.release_result", finish, round_number=1, side_label="B")
    _inject_t6_fault(monkeypatch, "record", "side.finish_owned", nested, round_number=1, side_label="B")
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is first
    text = (tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8")
    _assert_report_has_no_exception_text(text)
    assert '"_order"' not in text and '"_reason_use"' not in text
    report = json.loads(text)
    kinds = [event["kind"] for event in report["events"]]
    assert kinds.count("finding_backfill") == 1 and kinds.count("exception_backfill") == 1, kinds
    for event in report["events"]:
        assert not any(key.startswith("_") for key in event), event
        assert set(event) <= _Q5_EVENT_KEYS, event
    assert set(report["decision"]) == {"verdict", "reason_code", "winner_seq", "reason_seq"}
    assert (report["verdict"], report["reason_code"]) == ("FAIL", "HARNESS_ABORTED")


def _r11_boundary_original(monkeypatch, env, where, original):
    """在代表性的 except 安排「原本被捕捉的例外」；回傳 _record_interrupt 會在哪個接點收到 K′。"""
    if where == "dependency-boundary":
        _inject_exception_at(monkeypatch, env, "dut.verify_clean", original, round_number=1, side_label="B")
        return "side.verify_clean"
    if where == "finish-owned":
        _inject_t6_fault(monkeypatch, "observation", "side.release_result", original, round_number=1,
                         side_label="A")
        return "side.finish_owned"
    if where == "comparison":
        _inject_t6_fault(monkeypatch, "emit", "round.combine", original, round_number=1)
        return "round.projection"
    if where == "report-catch":
        _inject_exception_at(monkeypatch, env, "report.build", original)
        return "run.report_build"
    if where == "common-exit-guard":
        _inject_t6_fault(monkeypatch, "entry", "run.round_results_projection", original)
        return "run.common_exit"
    raise AssertionError(where)


@pytest.mark.parametrize("original_kind", [G, K])
@pytest.mark.parametrize("where", ["dependency-boundary", "finish-owned", "comparison", "report-catch",
                                   "common-exit-guard"])
def test_r11_ratified_known_limit_boundary_never_passes(tmp_path, monkeypatch, where, original_kind):
    """§3.9 已知限制的界線：原物件遺失，但最終不得為 PASS（第 11 輪追認條件 (e)）。

    在代表性的 except（依賴邊界、收尾段、比較區、報告 catch、共同出口 guard）先安排一個被捕捉的例外，
    再讓 K′ 在該 except 的第一個敘述到達（_record_interrupt 本身收到 K′，等同 K′ 在記錄原物件之前到達）。
    原本被捕捉的物件因此遺失（不在原始中斷清單，也沒有事件），這是已知的。斷言：run_ab 拋出非一般例外
    （K′）；沒有回傳值（沒有 PASS 結果回到呼叫端）；若有寫出報告，報告不是 PASS。
    報告 catch 取寫入前的 report.build。報告已原子寫入之後才被捕捉的中斷（例如 atomic_write_text 完成
    rename 之後）若再遇上 K′，磁碟上會留下先前寫出的報告（可能是 PASS），但 run_ab 仍拋 K′、沒有回傳值；
    這與 K 在最後一次寫入之後、任何 except 之外到達同屬一類，已列待決事項，不在本測試內。
    """
    env = _env(tmp_path)
    original, _type = _differential_exception(original_kind)
    late = KeyboardInterrupt("late interrupt at first statement")
    point = _r11_boundary_original(monkeypatch, env, where, original)
    record_original = ab_runner._record_interrupt
    hit = {"exc": None}

    def record_interrupt(state, exc, event_point, *args, **kwargs):
        if event_point == point and hit["exc"] is None:
            hit["exc"] = exc
            raise late
        return record_original(state, exc, event_point, *args, **kwargs)

    monkeypatch.setattr(ab_runner, "_record_interrupt", record_interrupt)
    captured = _capture_run_state(monkeypatch)
    outcome = {}
    with pytest.raises(BaseException) as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert hit["exc"] is original
    assert not isinstance(excinfo.value, Exception)
    assert excinfo.value is late
    assert "result" not in outcome
    journal = captured["state"].journal
    assert not any(item[0] is original for item in journal.interrupts)
    assert not any(exc is original for _seq, exc in journal.non_general)
    report_path = tmp_path / "out" / "ab-report.json"
    if report_path.is_file():
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert report["verdict"] != "PASS" and report["decision"]["verdict"] != "PASS"


# ---- 報告與實際結果不一致的情況（2026-12-03 編排者裁決 OD-112「報告寫入後才到的中斷」） ----------------
# 裁決：「報告寫入後才到的中斷」接受為 §3.9 的已知限制；PASS 證據必須同時有 PASS 報告與 run_ab 正常返回
# （CLI 結束碼 0）。run_ab 拋出例外時，磁碟上的報告不得當作 PASS 證據。下列每一格標明「有測試的保證」
# 或「已知限制」。


class _JsonioOs:
    """只替換 jsonio 模組看到的 os；真實的 atomic_write_text 照常執行，其他模組不受影響。"""

    def __init__(self, **overrides):
        self._overrides = overrides

    def __getattr__(self, name):
        if name in self._overrides:
            return self._overrides[name]
        return getattr(os, name)


def _report_write_attempt():
    """目前是否在第幾次報告原子寫入內（不在時為 None）。"""
    context = ab_runner._current_event_context()
    if context is not None and context[2] == "run.report_atomic_write":
        return context[3]
    return None


def _rename_then_raise(monkeypatch, exception, *, attempt=1):
    """第 attempt 次報告寫入：真實 atomic_write_text 完成 rename 後立刻拋 exception（模擬中斷在 rename 之後到達）。"""
    from tools.stage3 import jsonio

    original = jsonio.atomic_write_text
    state = {"injected": False}

    def write(target, content, *args, **kwargs):
        result = original(target, content, *args, **kwargs)
        if Path(target).name == "ab-report.json" and _report_write_attempt() == attempt and not state["injected"]:
            state["injected"] = True
            raise exception
        return result

    monkeypatch.setattr(jsonio, "atomic_write_text", write)
    return state


def _fail_jsonio_os(monkeypatch, name, error, *, attempts):
    """讓真實 atomic_write_text 在第 attempts 次報告寫入時，於 jsonio 的 os.<name> 拋 error。"""
    from tools.stage3 import jsonio

    real = getattr(os, name)
    hits = []

    def failing(*args, **kwargs):
        attempt = _report_write_attempt()
        if attempt in attempts and (name != "replace" or Path(args[1]).name == "ab-report.json"):
            hits.append(attempt)
            raise error
        return real(*args, **kwargs)

    monkeypatch.setattr(jsonio, "os", _JsonioOs(**{name: failing}))
    return hits


def _report_temp_files(out_dir):
    return sorted(path.name for path in Path(out_dir).rglob("ab-report.json.*"))


def _tree_bytes(root):
    return {path.relative_to(root).as_posix(): path.read_bytes()
            for path in sorted(Path(root).rglob("*")) if path.is_file()}


def _assert_disk_pass_without_result(tmp_path, excinfo, outcome):
    """已知限制的共同斷言：run_ab 拋非一般例外、沒有回傳值，但磁碟上留著 PASS 報告。"""
    assert not isinstance(excinfo.value, Exception)
    assert "result" not in outcome
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert (report["verdict"], report["decision"]["verdict"]) == ("PASS", "PASS")
    assert _report_temp_files(tmp_path / "out") == []
    return report


def test_r11_report_disk_guarantee_interrupt_after_rename_at_report_catch_first_statement_is_overwritten(
    tmp_path, monkeypatch,
):
    """分類：有測試的保證（第 12 輪驅動迴圈之後；原為已知限制，2026-12-03 編排者裁決 OD-112）。

    第 1 次報告嘗試用真實 atomic_write_text 完成 rename 後立刻拋 K（K 在 rename 之後到達）；報告 catch 捕捉 K
    時，K′ 在第一個敘述到達（_record_interrupt 收到 K 時拋 K′，作法同 known_limit_boundary）。原物件 K 遺失
    （已知限制一）；第 12 輪起 K′ 逸出 catch 後由 run_ab 的驅動迴圈接住並入冊，第 2 次報告嘗試覆寫報告。
    斷言：run_ab 拋 K′、沒有回傳結果物件、ab-report.json 存在且為 ABORTED（不是 PASS）、沒有殘留暫存檔。
    已知限制二的界線因此縮到「離開報告迴圈之後」（見 known_limit_interrupt_at_return_line）。
    """
    env = _env(tmp_path)
    first = KeyboardInterrupt("after rename")
    late = KeyboardInterrupt("late interrupt at report catch first statement")
    state = _rename_then_raise(monkeypatch, first)
    record_original = ab_runner._record_interrupt
    hit = {"exc": None}

    def record_interrupt(run_state, exc, point, *args, **kwargs):
        if point == "run.report_atomic_write" and hit["exc"] is None:
            hit["exc"] = exc
            raise late
        return record_original(run_state, exc, point, *args, **kwargs)

    monkeypatch.setattr(ab_runner, "_record_interrupt", record_interrupt)
    outcome = {}
    with pytest.raises(BaseException) as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert state["injected"] and hit["exc"] is first
    assert excinfo.value is late
    assert "result" not in outcome
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == ("ABORTED", "HARNESS_ABORTED")
    assert _report_temp_files(tmp_path / "out") == []


def test_r11_report_disk_known_limit_interrupt_at_return_line(tmp_path, monkeypatch):
    """分類：已知限制（2026-12-03 編排者裁決 OD-112）。

    報告寫入成功、離開報告迴圈之後、return 之前，K 到達。注入點是報告迴圈之後第一個被讀取的屬性
    ``_EventJournal.first_interrupt``：只在報告檔已存在時拋 K。與 return 那一行等價的理由：迴圈結束到
    ``return result`` 之間只有讀 first_interrupt／first_non_general、兩個 if 判斷與 return，全都不在任何
    try 內；K 在其中任一點到達，都直接離開 run_ab，報告已在本次嘗試寫入、沒有回傳值，結果相同。
    磁碟上此時是 PASS 報告，屬已知限制；PASS 證據須同時有 run_ab 正常返回（CLI 結束碼 0）。
    斷言：run_ab 拋 K、沒有回傳結果物件、ab-report.json 存在且 verdict 為 PASS。
    """
    env = _env(tmp_path)
    interrupt = KeyboardInterrupt("at return line")
    report_path = tmp_path / "out" / "ab-report.json"
    original = ab_runner._EventJournal.first_interrupt
    state = {"injected": False}

    def first_interrupt(journal):
        if report_path.is_file() and not state["injected"]:
            state["injected"] = True
            raise interrupt
        return original.fget(journal)

    monkeypatch.setattr(ab_runner._EventJournal, "first_interrupt", property(first_interrupt))
    outcome = {}
    with pytest.raises(BaseException) as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert state["injected"]
    assert excinfo.value is interrupt
    _assert_disk_pass_without_result(tmp_path, excinfo, outcome)


def test_r11_report_disk_known_limit_rename_interrupted_then_second_write_fails(tmp_path, monkeypatch):
    """分類：已知限制的變體（2026-12-03 編排者裁決 OD-112）。

    第 1 次寫入完成 rename 後拋 K，K 正常入冊；第 2 次報告嘗試的真實寫入在 os.replace 拋 OSError(ENOSPC)。
    磁碟留著第 1 次的 PASS 報告，run_ab 重拋 K。磁碟上此時是 PASS 報告，屬已知限制；PASS 證據須同時有
    run_ab 正常返回（CLI 結束碼 0）。另斷言第 2 次的暫存檔已刪除。
    """
    env = _env(tmp_path)
    interrupt = KeyboardInterrupt("after first rename")
    state = _rename_then_raise(monkeypatch, interrupt)
    hits = _fail_jsonio_os(monkeypatch, "replace", OSError(errno.ENOSPC, "synthetic no space"), attempts={2})
    captured = _capture_run_state(monkeypatch)
    outcome = {}
    with pytest.raises(BaseException) as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert state["injected"] and hits == [2]
    assert excinfo.value is interrupt
    _assert_disk_pass_without_result(tmp_path, excinfo, outcome)
    written = [(event["attempt"], event["exception_type"]) for event in captured["state"].journal.events
               if event["point"] == "run.report_atomic_write" and event["kind"] == "exception"]
    assert written == [(1, "KeyboardInterrupt"), (2, "OSError")]


def test_r11_report_disk_guarantee_rename_interrupted_then_second_write_overwrites(tmp_path, monkeypatch):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    第 1 次 rename 完成後拋 K，K 正常入冊；第 2 次報告嘗試成功覆寫。磁碟上的報告 verdict 不是 PASS
    （ABORTED／HARNESS_ABORTED），含 K 的事件；run_ab 重拋 K；沒有殘留暫存檔。既有的
    test_report_cleanup_interrupt_retries_and_reraises_same_object 是在呼叫寫入前中斷，不含 rename 之後的情形。
    """
    env = _env(tmp_path)
    interrupt = KeyboardInterrupt("after first rename")
    state = _rename_then_raise(monkeypatch, interrupt)
    outcome = {}
    with pytest.raises(BaseException) as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert state["injected"]
    assert excinfo.value is interrupt
    assert "result" not in outcome
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == ("ABORTED", "HARNESS_ABORTED")
    assert any(event["point"] == "run.report_atomic_write" and event["attempt"] == 1
               and event["exception_type"] == "KeyboardInterrupt" for event in report["events"])
    assert _report_temp_files(tmp_path / "out") == []


def test_r11_report_disk_guarantee_existing_out_dir_with_pass_report_is_refused(tmp_path):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    輸出目錄已存在且裡面有上一次的 PASS 報告：run_ab 以 HarnessError(HARNESS_MANIFEST_INVALID) 拒絕；
    沒有任何命令被執行；該檔位元組完全不變；目錄內沒有新增任何檔案。
    """
    env = _env(tmp_path)
    out = tmp_path / "out"
    out.mkdir()
    (out / "ab-report.json").write_bytes(json.dumps({"verdict": "PASS", "reason_code": None}).encode("utf-8"))
    before = _tree_bytes(out)
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert (excinfo.value.code, excinfo.value.detail) == ("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
    assert env.recorded() == []
    assert _tree_bytes(out) == before
    assert sorted(path.name for path in out.iterdir()) == ["ab-report.json"]


def test_r11_report_disk_guarantee_sequential_runs_cannot_share_out_dir(tmp_path):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    兩次執行依序共用同一個輸出目錄：第一次正常 PASS 完成；第二次被拒絕（HARNESS_MANIFEST_INVALID），
    沒有任何新命令，第一次的報告與所有附件位元組不變。
    """
    env = _env(tmp_path)
    first = _run(tmp_path, env)
    assert first.verdict == "PASS"
    out = tmp_path / "out"
    before = _tree_bytes(out)
    recorded = len(env.recorded())
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert (excinfo.value.code, excinfo.value.detail) == ("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
    assert len(env.recorded()) == recorded
    assert _tree_bytes(out) == before


def test_r11_report_disk_guarantee_out_dir_created_after_existence_check_is_refused(tmp_path, monkeypatch):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    競態：os.path.lexists 對 out_dir 回 False，但目錄其實已存在且有 PASS 報告（模擬另一個執行在檢查後
    搶先建立）。由 mkdir(exist_ok=False) 的 FileExistsError 分支拒絕；沒有任何命令；既有檔案不變。
    """
    env = _env(tmp_path)
    out = tmp_path / "out"
    out.mkdir()
    (out / "ab-report.json").write_bytes(json.dumps({"verdict": "PASS", "reason_code": None}).encode("utf-8"))
    before = _tree_bytes(out)
    original = os.path.lexists
    checked = []

    def lexists(target):
        if Path(target) == out:
            checked.append(target)
            return False
        return original(target)

    monkeypatch.setattr(os.path, "lexists", lexists)
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert checked
    assert (excinfo.value.code, excinfo.value.detail) == ("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
    assert isinstance(excinfo.value.__cause__, FileExistsError)
    assert env.recorded() == []
    assert _tree_bytes(out) == before


def _capture_inventory(monkeypatch):
    original = ab_runner._output_files
    captured = []

    def output_files(*args, **kwargs):
        files, error = original(*args, **kwargs)
        captured.append(list(files))
        return files, error

    monkeypatch.setattr(ab_runner, "_output_files", output_files)
    return captured


@pytest.mark.parametrize(("name", "error"), [
    ("replace", OSError(errno.ENOSPC, "synthetic no space at replace")),
    ("fsync", OSError(errno.EACCES, "synthetic fsync denied")),
], ids=["replace-enospc", "fsync-eacces"])
def test_r11_report_disk_guarantee_report_write_failure_leaves_no_report_or_temp(tmp_path, monkeypatch, name, error):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    不換掉 atomic_write_text，而是在 jsonio 內讓真實寫入失敗：os.replace 拋 ENOSPC，或寫暫存檔的 os.fsync
    拋 EACCES。兩次報告嘗試都失敗：run_ab 拋 RuntimeError、沒有回傳值；out_dir 內沒有 ab-report.json，
    也沒有殘留的 ab-report.json.*.tmp；列冊過的其他附件仍在、內容不變。
    """
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    inventory = _capture_inventory(monkeypatch)
    hits = _fail_jsonio_os(monkeypatch, name, error, attempts={1, 2})
    outcome = {}
    with pytest.raises(RuntimeError, match="ab-report.json 收尾失敗") as excinfo:
        outcome["result"] = _run(tmp_path, env)
    assert excinfo.value.__cause__ is error
    assert hits == [1, 2]
    assert "result" not in outcome
    out = tmp_path / "out"
    assert not (out / "ab-report.json").exists()
    assert _report_temp_files(out) == []
    assert inventory and inventory[0]
    for item in inventory[0]:
        assert jsonio.sha256_file(out / item["path"]) == item["sha256"], item["path"]


def test_r11_report_disk_guarantee_first_real_write_fails_second_succeeds(tmp_path, monkeypatch):
    """分類：有測試的保證（2026-12-03 編排者裁決 OD-112 要求列舉）。

    第 1 次真實寫入在 jsonio 的 os.replace 拋 ENOSPC、第 2 次成功：最終報告存在、沒有殘留暫存檔、判定不是
    PASS（R10 的 INFRA 候選，INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR），回傳結果與報告一致。既有的
    test_report_oserror_retries_and_writes_infra_candidate 整個換掉 atomic_write_text（寫入前就失敗，
    不會產生暫存檔），因此另加此格走真實寫入。
    """
    env = _env(tmp_path)
    hits = _fail_jsonio_os(monkeypatch, "replace", OSError(errno.ENOSPC, "synthetic no space"), attempts={1})
    result = _run(tmp_path, env)
    assert hits == [1]
    report = _report(result)
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert (report["verdict"], report["reason_code"]) == (result.verdict, result.reason_code)
    assert _report_temp_files(tmp_path / "out") == []


def _fail_report_replace_and_unlink(monkeypatch, *, replace_attempts):
    """真實 atomic_write_text：第 replace_attempts 次報告寫入的 os.replace 拋 ENOSPC，之後 jsonio 刪暫存檔的
    os.unlink 拋 EROFS（模擬寫入錯誤後檔案系統轉唯讀）。回傳 (replace 失敗的嘗試, unlink 被呼叫的嘗試)。"""
    from tools.stage3 import jsonio

    real_replace = os.replace
    replace_hits, unlink_calls = [], []

    def replace(src, dst, *args, **kwargs):
        attempt = _report_write_attempt()
        if attempt in replace_attempts and Path(dst).name == "ab-report.json":
            replace_hits.append(attempt)
            raise OSError(errno.ENOSPC, "synthetic no space at replace")
        return real_replace(src, dst, *args, **kwargs)

    def unlink(target, *args, **kwargs):
        attempt = _report_write_attempt()
        if attempt is not None:
            unlink_calls.append(attempt)
            raise OSError(errno.EROFS, "synthetic read-only file system")
        return os.unlink(target, *args, **kwargs)

    monkeypatch.setattr(jsonio, "os", _JsonioOs(replace=replace, unlink=unlink))
    return replace_hits, unlink_calls


def _assert_known_limit_3_disk(out_dir, residue_count):
    """已知限制 3 的共同斷言：報告本名只會是 INFRA 或不存在；殘留檔名不是本名。回傳殘留檔的 verdict。"""
    report_path = out_dir / "ab-report.json"
    if report_path.exists():
        assert json.loads(report_path.read_text(encoding="utf-8"))["verdict"] == "INFRA_ERROR"
    residues = sorted(path for path in out_dir.rglob("*") if path.is_file() and path.name.startswith("ab-report.json")
                      and path != report_path)
    assert len(residues) == residue_count, residues
    for residue in residues:
        assert residue.parent == out_dir
        assert residue.name.startswith("ab-report.json.") and residue.name.endswith(".tmp")
        assert residue.name != "ab-report.json"
    return sorted(json.loads(residue.read_text(encoding="utf-8"))["verdict"] for residue in residues)


def test_r11_report_disk_known_limit_temp_residue_after_first_write_and_unlink_fail(tmp_path, monkeypatch):
    """分類：已知限制 3（2026-12-03 編排者裁決 OD-112）。

    第 1 次報告寫入時，真實 atomic_write_text 的 os.replace 拋 ENOSPC，刪暫存檔的 os.unlink 又拋 EROFS；
    第 2 次寫入成功。run_ab 正常返回 INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR，ab-report.json 是 INFRA 且與
    回傳一致；out_dir 恰好殘留 1 個暫存檔，內容是第 1 次嘗試序列化的報告（verdict 為 PASS）。
    磁碟上會殘留暫存檔，內容可能是 PASS；ab-report.json 只會是 INFRA 或不存在。PASS 證據須同時有 PASS
    報告與 run_ab 正常返回；殘留檔一律不得當證據。斷言殘留檔名以 ab-report.json. 開頭、以 .tmp 結尾、
    不等於 ab-report.json：「ingest 只讀本名」這條規則依賴這個命名。日後 jsonio 若改善清理方式或改了
    命名，這格會變紅，屆時更新本格與 §3.9。
    """
    env = _env(tmp_path)
    replace_hits, unlink_calls = _fail_report_replace_and_unlink(monkeypatch, replace_attempts={1})
    result = _run(tmp_path, env)
    assert replace_hits == [1]
    assert unlink_calls == [1]
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    report = _report(result)
    assert (report["verdict"], report["reason_code"]) == (result.verdict, result.reason_code)
    assert _assert_known_limit_3_disk(tmp_path / "out", 1) == ["PASS"]


def test_r11_report_disk_known_limit_temp_residue_after_both_writes_and_unlinks_fail(tmp_path, monkeypatch):
    """分類：已知限制 3（2026-12-03 編排者裁決 OD-112）。

    兩次報告寫入的 os.replace 都拋 ENOSPC，刪暫存檔的 os.unlink 也都拋 EROFS。run_ab 拋 RuntimeError、
    沒有回傳值；沒有 ab-report.json；留下 2 個殘留暫存檔（第 1 次的 PASS、第 2 次的 INFRA 序列化）。
    磁碟上會殘留暫存檔，內容可能是 PASS；ab-report.json 只會是 INFRA 或不存在。PASS 證據須同時有 PASS
    報告與 run_ab 正常返回；殘留檔一律不得當證據。斷言殘留檔名以 ab-report.json. 開頭、以 .tmp 結尾、
    不等於 ab-report.json：「ingest 只讀本名」這條規則依賴這個命名。日後 jsonio 若改善清理方式或改了
    命名，這格會變紅，屆時更新本格與 §3.9。
    """
    env = _env(tmp_path)
    replace_hits, unlink_calls = _fail_report_replace_and_unlink(monkeypatch, replace_attempts={1, 2})
    outcome = {}
    with pytest.raises(RuntimeError, match="ab-report.json 收尾失敗"):
        outcome["result"] = _run(tmp_path, env)
    assert replace_hits == [1, 2]
    assert unlink_calls == [1, 2]
    assert "result" not in outcome
    assert not (tmp_path / "out" / "ab-report.json").exists()
    assert _assert_known_limit_3_disk(tmp_path / "out", 2) == ["INFRA_ERROR", "PASS"]


# ---- R11-02：依賴回傳文字的已知缺口（釘住現狀；來源端由後續 PR 修） --------------------------------

_R11_02_SENTINEL = "/r11-leak-root/operator/.config/secret --password=r11-leak-sentinel"
def _r11_02_scenarios():
    def boundary(monkeypatch, env):
        _inject_exception_at(monkeypatch, env, "diff.diff_l15", RuntimeError(_R11_02_SENTINEL), round_number=1)
        return {}

    def boundary_release(monkeypatch, env):
        _inject_exception_at(monkeypatch, env, "release.snapshot_from_endpoints",
                             HarnessError("HARNESS_RELEASE_UNCONFIRMED", _R11_02_SENTINEL),
                             round_number=1, side_label="A")
        return {}

    def run_side_internal(monkeypatch, env):
        from tools.stage3.suites import l15_functest

        original = l15_functest.run

        def broken(*args, **kwargs):
            if args[1].label == "B":
                raise RuntimeError(_R11_02_SENTINEL)
            return original(*args, **kwargs)

        monkeypatch.setattr(l15_functest, "run", broken)
        return {}

    def endpoints_write(monkeypatch, env):
        original = suites._write_json

        def broken(path, *args, **kwargs):
            if Path(path).name == suites.REPORT_ENDPOINTS and Path(path).parent.parent.name == "r1-B":
                raise OSError(_R11_02_SENTINEL)
            return original(path, *args, **kwargs)

        monkeypatch.setattr(suites, "_write_json", broken)
        return {}

    def required_cases_invalid(monkeypatch, env):
        original = ab_manifest.verify_case_coverage

        def broken(*args, **kwargs):
            context = ab_runner._current_event_context()
            if context is not None and context[2] == "side.verify_frozen" and context[1] == "B":
                raise HarnessError("HARNESS_MANIFEST_INVALID", _R11_02_SENTINEL)
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_manifest, "verify_case_coverage", broken)
        return {}

    def trusted_pair_invalid(monkeypatch, env):
        original = ab_manifest.load_manifest
        monkeypatch.setattr(ab_manifest, "load_manifest", lambda *args, **kwargs: replace(
            original(*args, **kwargs), exit_item_id="S3-L15-RELEASE-AB-WINDOWS"))

        def broken(*_args, **_kwargs):
            raise HarnessError("HARNESS_MANIFEST_INVALID", _R11_02_SENTINEL)

        monkeypatch.setattr(ab_manifest, "_validate_windows_l15_transport", broken)
        return {"trusted_pair_map": {}}

    return (("boundary-comparator", boundary), ("boundary-release", boundary_release),
            ("t5b-run-side", run_side_internal), ("t5b-endpoints-write", endpoints_write),
            ("t3-required-cases", required_cases_invalid), ("t3-trusted-pair", trusted_pair_invalid))


_DIFFERENTIAL_HARNESS_RULES = (
    # (id, injection, point, explicit HarnessError code, derived release/cleanup result)
    ("fresh-instance", "dut.fresh_instance", "side.fresh_instance", "HARNESS_DUT_NOT_CLEAN", None),
    ("verify-clean", "dut.verify_clean", "side.verify_clean", "HARNESS_DUT_NOT_CLEAN", None),
    ("suite-entry", "suites.run_side", "side.suite", "HARNESS_SUITE_INFRA_ERROR", None),
    ("release-paths", "suites.release_match_paths", "side.release_match_paths",
     "HARNESS_RELEASE_UNCONFIRMED", "side.release_result"),
    ("release-snapshot", "release.snapshot_from_endpoints", "side.snapshot",
     "HARNESS_RELEASE_UNCONFIRMED", "side.release_result"),
    ("release-verifier", "release.verify_released", "side.verify_released",
     "HARNESS_RELEASE_UNCONFIRMED", "side.release_result"),
    ("cleanup", "dut.cleanup_instance", "side.cleanup",
     "HARNESS_RELEASE_UNCONFIRMED", "side.cleanup_result"),
)


@pytest.mark.parametrize(
    ("case_id", "inject", "point", "reason", "derived_point"),
    _DIFFERENTIAL_HARNESS_RULES,
    ids=[row[0] for row in _DIFFERENTIAL_HARNESS_RULES],
)
def test_run_ab_events_match_handwritten_rule_oracle_for_harness_errors(
    tmp_path, monkeypatch, case_id, inject, point, reason, derived_point,
):
    """手寫 §3.3/3.4 HarnessError 規則表逐列執行；七個適用接點固定全列，非隨機抽樣。

    釋放三接點與 cleanup 另驗 derived cause_seq；verify_clean／suite entry 保留實際缺 endpoints
    與 release 後果，不把 H 壓成單一事件。
    """
    env = _env(tmp_path)
    injected = HarnessError(reason, f"synthetic {case_id} rejection: {_SECRET_MESSAGE}")
    state = _inject_exception_at(
        monkeypatch, env, inject, injected, round_number=1, side_label="B",
    )
    created, _released, cleaned = _install_cleanup_spies(monkeypatch)
    captured = _capture_run_state(monkeypatch)
    result = _run(tmp_path, env)
    report = _report(result)
    _assert_report_has_no_exception_text(Path(result.report_path).read_text(encoding="utf-8"))
    _assert_owned_instances_finished(captured["state"].journal.events, created, cleaned)

    assert state["injected"]
    expected = [
        _oracle_event(1, "INFRA_ERROR", reason, round=1, side="B", point=point,
                      kind="exception", stop="block_sides", use="round_abort",
                      exception_type="HarnessError"),
    ]
    if case_id in {"verify-clean", "suite-entry"}:
        expected.extend([
            _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="B",
                          point="side.release_result", kind="value", stop="block_sides",
                          use="round_abort"),
            _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                          point="run.output_inventory", kind="value", use="run_only"),
        ])
    if derived_point is not None:
        expected.append(_oracle_event(
            len(expected) + 1, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="B",
            point=derived_point, kind="derived", stop="block_sides", use="round_abort",
            cause_seq=1,
        ))
    _assert_public_events_match_oracle(report, expected, (("A", "B"),))
    assert (result.verdict, result.reason_code) == ("INFRA_ERROR", reason)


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


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_side_started_at_failure_skips_frozen_git_and_later_sides(
    tmp_path, monkeypatch, exception_kind,
):
    env = _env(tmp_path, reverify=True)
    injected = {
        "runtime-error": RuntimeError("start timestamp failed"),
        "keyboard-interrupt": KeyboardInterrupt("start timestamp interrupted"),
        "system-exit": SystemExit(17),
    }[exception_kind]
    state = _inject_exception_at(
        monkeypatch, env, "runner.timestamp_side_start", injected, round_number=1, side_label="A",
    )

    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(type(injected)) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None

    _assert_no_runner_commands_since_injection(env, state)
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    expected = {
        "runtime-error": ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
        "keyboard-interrupt": ("ABORTED", "HARNESS_ABORTED"),
        "system-exit": ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
    }[exception_kind]
    assert (report["verdict"], report["reason_code"]) == expected
    assert result is None or (result.verdict, result.reason_code) == expected
    assert any(event["point"] == "side.started_at" and event["side"] == "A"
               and event["round"] == 1 for event in report["events"])
    assert not any(event["point"] == "side.verify_frozen" for event in report["events"])
    assert not any(event["side"] == "B" or event["round"] == 2 for event in report["events"])
    assert not any(side["label"] == "B" for side in report["sides"])
    verdict, reason, stop, type_name = {
        "runtime-error": ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "RuntimeError"),
        "keyboard-interrupt": ("ABORTED", "HARNESS_ABORTED", "stop_run", "KeyboardInterrupt"),
        "system-exit": ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run", "SystemExit"),
    }[exception_kind]
    _assert_public_events_match_oracle(report, [
        _oracle_event(1, verdict, reason, round=1, side="A", point="side.started_at",
                      kind="exception", stop=stop, use="round_abort",
                      exception_type=type_name),
    ], (("A", "B"), ("B", "A")))


@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_t6_findings_projection_failure_still_finishes_owned_instance(
    tmp_path, monkeypatch, exception_kind,
):
    from tools.stage3 import ab_runner as runner_module

    env = _env(tmp_path, reverify=True)
    injected = {
        "runtime-error": RuntimeError(f"projection failed under {tmp_path}"),
        "keyboard-interrupt": KeyboardInterrupt("projection interrupted"),
        "system-exit": SystemExit(18),
    }[exception_kind]
    original = runner_module._collect_findings
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    state: dict[str, Any] = {"injected": False}

    def fail_projection(state_arg, progress, *args, **kwargs):
        if progress.label == "A" and progress.round == 1 and not state["injected"]:
            state["injected"] = True
            state["recorded_calls_at_injection"] = len(env.recorded())
            raise injected
        return original(state_arg, progress, *args, **kwargs)

    monkeypatch.setattr(runner_module, "_collect_findings", fail_projection)
    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(type(injected)) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        result = None

    assert state["injected"]
    assert created == [("A", 1)] if exception_kind != "runtime-error" else created[0] == ("A", 1)
    assert ("A", 1) in cleaned
    assert cleaned.count(("A", 1)) == 1
    assert len(released) >= 1
    if exception_kind != "runtime-error":
        _assert_no_runner_commands_since_injection(env, state)
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    expected = {
        "runtime-error": ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
        "keyboard-interrupt": ("ABORTED", "HARNESS_ABORTED"),
        "system-exit": ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
    }[exception_kind]
    assert (report["verdict"], report["reason_code"]) == expected
    assert any(event["point"] == "side.collect_findings_projection"
               and event["exception_type"] == type(injected).__name__ for event in report["events"])
    assert result is None or (result.verdict, result.reason_code) == expected


def test_run_common_exit_repairs_owned_side_without_duplicate_cleanup(tmp_path, monkeypatch):
    from tools.stage3 import dut_state

    env = _env(tmp_path)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(env.a_daemon_pid,)]})
    injected = KeyboardInterrupt("interrupt while projecting failed release")
    original_emit = ab_runner._emit_candidate
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    state = {"injected": False}

    def interrupt_release_projection(run_state, point, *args, **kwargs):
        if point == "side.release_result" and not state["injected"]:
            state["injected"] = True
            raise injected
        return original_emit(run_state, point, *args, **kwargs)

    monkeypatch.setattr(ab_runner, "_emit_candidate", interrupt_release_projection)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env, probe)
    assert excinfo.value is injected
    assert state["injected"]
    assert created == [("A", 1)]
    assert released == [1]
    assert cleaned == [("A", 1)]

    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    side_a = next(side for side in report["sides"] if side["label"] == "A")
    assert side_a["release"]["released"] is False
    assert any(event["point"] == "side.finish_owned"
               and event["exception_type"] == "KeyboardInterrupt" for event in report["events"])
    assert any(event["point"] == "side.release_result"
               and event["verdict"] == "INFRA_ERROR" for event in report["events"])
    assert not any(side["label"] == "B" for side in report["sides"])


@pytest.fixture(scope="module")
def _exception_product_template(tmp_path_factory):
    """只讀 repo 範本；每個參數格都由其建立獨立副本。"""
    return _env(tmp_path_factory.mktemp("stage3-ab-exception-product-template"), b_product_fail_rounds=(1,))


@pytest.fixture(scope="module")
def _exception_safety_template(tmp_path_factory):
    return _env(tmp_path_factory.mktemp("stage3-ab-exception-safety-template"))


@pytest.fixture
def _exception_product_env(tmp_path, _exception_product_template):
    env = _exception_product_template.isolated(tmp_path / "exception-product")
    _prepare_exception_matrix_env(env)
    return env


@pytest.fixture
def _exception_safety_env(tmp_path, _exception_safety_template):
    env = _exception_safety_template.isolated(tmp_path / "exception-safety")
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
    expected_result = _expected_exception_matrix_result(point, exception_kind, after_identity)
    assert (report["verdict"], report["reason_code"]) == expected_result, (point, exception_kind, report)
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
    if exception_kind == "runtime-error":
        expected_preflight = ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR") if point == "runner.timestamp_side_end" else (
            "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT"
        )
    elif exception_kind == "keyboard-interrupt":
        expected_preflight = ("ABORTED", "HARNESS_ABORTED")
    else:
        expected_preflight = ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert (report["verdict"], report["reason_code"]) == expected_preflight, (point, exception_kind, report)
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
        ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
        if connection == "release-cleanup" and order == "interrupt-exit"
        else
        ("ABORTED", "HARNESS_ABORTED")
        if connection in {"b-suite-report", "suite-cleanup"} and order == "two-interrupts"
        else ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
        if order == "two-interrupts"
        else ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    )
    assert (report["verdict"], report["reason_code"]) == expected
    if connection == "release-cleanup" and order == "interrupt-exit":
        verify_k = next(event for event in report["events"]
                        if event["point"] == "side.verify_released"
                        and event["exception_type"] == "KeyboardInterrupt")
        derived_release = next(event for event in report["events"]
                               if event["point"] == "side.release_result"
                               and event["kind"] == "derived"
                               and event["reason_code"] == "HARNESS_RELEASE_UNCONFIRMED")
        cleanup_s = next(event for event in report["events"]
                         if event["point"] == "side.cleanup" and event["exception_type"] == "SystemExit")
        cleanup_retry = next(event for event in report["events"]
                             if event["point"] == "side.cleanup" and event["attempt"] == 2
                             and event["kind"] == "observation")
        assert derived_release["cause_seq"] == verify_k["seq"]
        assert verify_k["seq"] < derived_release["seq"] < cleanup_s["seq"]
        assert cleanup_s["seq"] < cleanup_retry["seq"]
        _assert_public_events_match_oracle(report, [
            _oracle_event(1, "ABORTED", "HARNESS_ABORTED", round=1, side="A",
                          point="side.verify_released", kind="exception", stop="stop_run",
                          use="round_abort", exception_type="KeyboardInterrupt"),
            _oracle_event(2, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                          point="side.release_result", kind="derived", stop="block_sides",
                          use="round_abort", cause_seq=1),
            _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=1, side="A",
                          point="side.cleanup", kind="exception", stop="stop_run",
                          use="round_abort", exception_type="SystemExit"),
        ], (("A", "B"),))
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


# ==== 第 12 輪（terra R12-01～R12-06）與第 12 輪追加（整條路徑掃描、例外處理稽核表） =====================
#
# 依據：第 11 輪「可信基底」裁決——基底內的一般例外（G）不在故障模型內，但 K／S 在任何時點到達都在模型內；
# 唯一例外是已知限制一（K／S 在 except 的第一個敘述之前到達）、已知限制二（K／S 在報告 rename 完成之後
# 到達）與已知限制三（jsonio 暫存檔殘留）。逐行注入用 sys.settrace 的 line 事件：trace 函式拋出的例外
# 如同在該行之前拋出。CPython 在 Linux 與 Windows 都支援 settrace；其他實作直接 skip（見 _SETTRACE_OK）。

_SETTRACE_OK = sys.implementation.name == "cpython" and hasattr(sys, "settrace")
_settrace_only = pytest.mark.skipif(not _SETTRACE_OK, reason="逐行注入需要 CPython 的 sys.settrace")
_MONITORING_OK = sys.implementation.name == "cpython" and hasattr(sys, "monitoring")
_monitoring_only = pytest.mark.skipif(
    not _MONITORING_OK, reason="證據不足：需要 sys.monitoring（Python 3.12+）且有可用的監測工具 ID",
)
_AB_RUNNER_CODE_FILE = ab_runner._EventJournal.create.__code__.co_filename

# 掃描器從產品讀取的名稱與呼叫錨點集中登錄；固定測試會逐項對照產品 AST。
_SCAN_SEAM_REGISTRY = {
    "qualname.run_ab": ("qualname", "run_ab", ""),
    "qualname.secure_output": ("qualname", "run_ab.<locals>.secure_output", ""),
    "qualname.call_inventory": ("qualname", "run_ab.<locals>.call_inventory", ""),
    "qualname.record_finished_at": ("qualname", "run_ab.<locals>.record_finished_at", ""),
    "qualname.stage_cleanup": ("qualname", "_run_side.<locals>.finish_owned.<locals>.stage_cleanup", ""),
    "qualname.record_interrupt": ("qualname", "_EventJournal.record_interrupt", ""),
    "qualname.common_exit": ("qualname", "run_ab.<locals>.common_exit", ""),
    "local.output_secured": ("local", "output_secured", "run_ab.<locals>.secure_output"),
    "local.inventory_outcome": ("local", "inventory_outcome", "run_ab"),
    "local.finished": ("local", "finished", "run_ab"),
    "local.progress": ("local", "progress", "_run_side.<locals>.finish_owned.<locals>.stage_cleanup"),
    "local.state": ("local", "state", "run_ab"),
    "local.report_attempt": ("local", "report_attempt", "run_ab.<locals>.common_exit"),
    "mapping.value": ("mapping_key", "value", "run_ab"),
    "mapping.attempts": ("mapping_key", "attempts", "run_ab"),
    "mapping.terminal": ("mapping_key", "terminal", "run_ab"),
    "mapping.primary_value": ("mapping_key", "primary_value", "run_ab"),
    "mapping.fallback_value": ("mapping_key", "fallback_value", "run_ab"),
    "mapping.primary_attempts": ("mapping_key", "primary_attempts", "run_ab"),
    "mapping.fallback_attempts": ("mapping_key", "fallback_attempts", "run_ab"),
    "mapping.primary_failed": ("mapping_key", "primary_failed", "run_ab"),
    "mapping.fallback_failed": ("mapping_key", "fallback_failed", "run_ab"),
    "attribute.cleanup_returned": ("attribute", "cleanup_returned", "_SideProgress"),
    "attribute.cleanup_attempts": ("attribute", "cleanup_attempts", "_SideProgress"),
    "attribute.cleanup_entered": ("attribute", "cleanup_entered", "_SideProgress"),
    "attribute.identity_verified": ("attribute", "identity_verified", "_SideProgress"),
    "attribute.sides": ("attribute", "sides", "_RunState"),
    "attribute.journal": ("attribute", "journal", "_RunState"),
    "attribute.round": ("attribute", "round", "_SideProgress"),
    "attribute.label": ("attribute", "label", "_SideProgress"),
    "anchor.inventory_call": (
        "text_anchor", 'state, "run.output_inventory", inventory,', "run_ab.<locals>.call_inventory",
    ),
    "anchor.finished_primary": (
        "text_anchor", 'state, "run.finished_at", finish_timestamp,', "run_ab.<locals>.record_finished_at",
    ),
    "anchor.finished_fallback": (
        "text_anchor", 'state, "run.finished_at_fallback", fallback_timestamp,',
        "run_ab.<locals>.record_finished_at",
    ),
}


def _scan_product_functions(tree):
    """建立產品 AST 函式 qualname 對照，格式與 code object 的 qualname 一致。"""
    functions = {}

    def visit(node, parent="", local_parent=False):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                qualname = (f"{parent}.<locals>.{child.name}" if local_parent else
                            f"{parent}.{child.name}" if parent else child.name)
                functions[qualname] = child
                visit(child, qualname, True)
            elif isinstance(child, ast.ClassDef):
                qualname = f"{parent}.{child.name}" if parent else child.name
                visit(child, qualname, False)

    visit(tree)
    return functions


def _scan_product_classes(tree):
    return {node.name: node for node in ast.walk(tree) if isinstance(node, ast.ClassDef)}


def _scan_seam_registry_problems(source):
    tree = ast.parse(source)
    functions = _scan_product_functions(tree)
    classes = _scan_product_classes(tree)
    problems = []
    lines = source.splitlines()
    for label, (kind, value, owner) in _SCAN_SEAM_REGISTRY.items():
        function = functions.get(owner) if owner else None
        class_node = classes.get(owner) if owner else None
        if kind == "qualname":
            if value not in functions:
                problems.append(f"{label}: 產品函式不存在 {value}")
            continue
        if kind == "attribute" and class_node is not None:
            class_fields = {
                target.id
                for node in ast.walk(class_node)
                if isinstance(node, (ast.AnnAssign, ast.Assign))
                for target in ([node.target] if isinstance(node, ast.AnnAssign) else node.targets)
                if isinstance(target, ast.Name)
            }
            if value not in class_fields:
                problems.append(f"{label}: 類別欄位名稱不存在 {owner}.{value}")
            continue
        if function is None:
            problems.append(f"{label}: 指定產品函式不存在 {owner}")
            continue
        segment = "\n".join(lines[function.lineno - 1:function.end_lineno])
        if kind == "local":
            names = {node.id for node in ast.walk(function) if isinstance(node, ast.Name)}
            args = {arg.arg for node in ast.walk(function) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
                    for arg in (*node.args.posonlyargs, *node.args.args, *node.args.kwonlyargs)}
            if value not in names | args:
                problems.append(f"{label}: 區域名稱不存在 {owner}.{value}")
        elif kind == "attribute":
            if not any(isinstance(node, ast.Attribute) and node.attr == value for node in ast.walk(function)):
                problems.append(f"{label}: 屬性名稱不存在 {owner}.{value}")
        elif kind == "mapping_key":
            if not any(isinstance(node, ast.Constant) and node.value == value for node in ast.walk(function)):
                problems.append(f"{label}: 區域狀態鍵不存在 {owner}[{value!r}]")
        elif kind == "text_anchor":
            count = segment.count(value)
            if count != 1:
                problems.append(f"{label}: 文字錨點 {value!r} 命中 {count} 次，預期恰好一次")
    return problems


def _scan_seam_value(key):
    return _SCAN_SEAM_REGISTRY[key][1]


def _scan_product_local(frame, key):
    return frame.f_locals.get(_scan_seam_value(key))


def _scan_product_mapping(mapping, key, default=None):
    return mapping.get(_scan_seam_value(key), default) if isinstance(mapping, dict) else default


def _scan_freeze(value):
    if isinstance(value, dict):
        return tuple(sorted((key, _scan_freeze(item)) for key, item in value.items()))
    if isinstance(value, (list, tuple)):
        return tuple(_scan_freeze(item) for item in value)
    return value


def _code_span(code):
    lines = [line for _start, _end, line in code.co_lines() if line is not None]
    return code.co_firstlineno, max(lines or [code.co_firstlineno])


class _LineScan:
    """在 ab_runner.py 自己的 frame 內逐行追蹤（依賴的內部行不掃）。

    - 記錄模式（target=None）：依執行順序記下每個鍵第一次出現；鍵為 (函式 qualname, 行號, 事件 scope)，
      ``with_scope=False`` 時 scope 一律為 None。``accept(frame)`` 可再限定要記錄的 frame。
    - 注入模式：目標鍵第一次出現、該行執行之前拋 exception，只拋一次；之後不再追蹤。
    每次執行都在全新的 contextvars.Context 內，注入點若落在 _event_scope 的 reset 之前，事件 scope
    不會殘留到下一格。
    """

    def __init__(self, target=None, exception=None, *, with_scope=True, accept=None, active=None,
                 monitor_code=None, output_dir=None, expected_proof=None):
        self.target = target
        self.exception = exception
        self.with_scope = with_scope
        self.accept = accept
        self.active = active
        self.monitor_code = monitor_code
        self.output_dir = Path(output_dir) if output_dir is not None else None
        self.keys = []
        self.spans = {}
        self._seen = set()
        self.injected = False
        self.on_inject = None
        self.injection_frame = None
        self.secure_output_returned = False
        self.secure_proven = False
        self.proof_statement_observed = False
        self.proof_observation_count = 0
        self.proof_expected_at_injection = False
        # 記錄階段：每個鍵第一次出現時，證明敘述的儲存指令是否已被觀察到（不依賴行號）。
        self.proof_at_key = {}
        # 注入階段：記錄階段的 proof_at_key；注入格的「預期已觀察到證明」由它推導。
        self.expected_proof = expected_proof
        self.monitor_heartbeat_ok = False
        self.monitor_heartbeat_events = 0
        self.after_monitor_install = None
        self.created_output_identity = None
        self.physical_output_verified = False
        self.injected_s = False

    def _global(self, frame, event, _arg):
        if (event == "call" and (frame.f_code.co_filename == _AB_RUNNER_CODE_FILE
                                  or frame.f_code is self.monitor_code)):
            return self._local
        return None

    def _local(self, frame, event, _arg):
        if event != "line" or self.injected:
            return self._local
        if self.active is not None and not self.active():
            return self._local
        if self.accept is not None and not self.accept(frame):
            return self._local
        scope = ab_runner._EVENT_CONTEXT.get() if self.with_scope else None
        key = (frame.f_code.co_qualname, frame.f_lineno, scope)
        if key in self._seen:
            return self._local
        self._seen.add(key)
        if self.target is None:
            self.keys.append(key)
            self.proof_at_key[key] = bool(self.proof_statement_observed or self.secure_output_returned)
            self.spans.setdefault(frame.f_code.co_qualname, _code_span(frame.f_code))
        elif key == self.target:
            self.injected = True
            self.injection_frame = frame
            self.proof_expected_at_injection = bool((self.expected_proof or {}).get(key, False))
            if self.on_inject is not None:
                self.on_inject()
            raise self.exception
        return self._local

    def run(self, function):
        previous = sys.gettrace()
        monitoring = getattr(sys, "monitoring", None)
        if monitoring is None:
            pytest.skip("證據不足：注入後觀察需要 sys.monitoring（Python 3.12+）")
        tool_id = next((candidate for candidate in range(6) if monitoring.get_tool(candidate) is None), None)
        if tool_id is None:
            pytest.skip("證據不足：需要 sys.monitoring（Python 3.12+）且有可用的監測工具 ID")
        secure_code = self.monitor_code or _nested_code(
            ab_runner.run_ab.__code__, _SCAN_SEAM_REGISTRY["qualname.secure_output"][1],
        )
        proof_offset = (_scan_secure_proof_store_offset(secure_code)
                        if self.monitor_code is None else None)
        return_offsets = _scan_return_offsets(secure_code)
        heartbeat_code = _scan_monitor_heartbeat_probe.__code__
        instruction_event = monitoring.events.INSTRUCTION
        return_event = monitoring.events.PY_RETURN
        reserved = False
        tracing = False
        self.monitoring_tool_id = tool_id

        def observe_instruction(code, offset):
            if code is secure_code and offset == proof_offset:
                self.proof_statement_observed = True
                self.proof_observation_count += 1
            if code is secure_code and offset in return_offsets:
                # secure_output 即將返回；INSTRUCTION 在指令執行之前觸發，之後沒有 Python 層的中斷點。
                self.proof_statement_observed = True
                self.secure_output_returned = True
                self.proof_observation_count += 1

        def observe_return(code, _offset, _value):
            if code is heartbeat_code:
                self.monitor_heartbeat_events += 1

        primary_error = None
        try:
            monitoring.use_tool_id(tool_id, "stage3-ab-secure-observer")
            reserved = True
            monitoring.register_callback(tool_id, instruction_event, observe_instruction)
            monitoring.register_callback(tool_id, return_event, observe_return)
            # CPython 3.12 實測：同一個 code object 同時開 INSTRUCTION 與 PY_RETURN 時，進程內第一次執行
            # 收不到任何 INSTRUCTION 事件；所以 secure_output 只開 INSTRUCTION，返回改看 RETURN 指令，
            # PY_RETURN 只留給心跳探針。
            monitoring.set_local_events(tool_id, secure_code, instruction_event)
            monitoring.set_local_events(tool_id, heartbeat_code, return_event)
            if self.after_monitor_install is not None:
                self.after_monitor_install(monitoring, tool_id, instruction_event, return_event)

            def traced():
                nonlocal tracing
                sys.settrace(self._global)
                tracing = True
                try:
                    return function()
                finally:
                    sys.settrace(previous)
                    tracing = False
                    self._monitor_heartbeat_probe()
                    self.monitor_heartbeat_ok = self.monitor_heartbeat_events == 1

            return contextvars.Context().run(traced)
        except BaseException as exc:
            primary_error = exc
            raise
        finally:
            if tracing:
                sys.settrace(previous)
            cleanup_error = None
            if reserved:
                for code in (secure_code, heartbeat_code):
                    try:
                        monitoring.set_local_events(tool_id, code, 0)
                    except BaseException as exc:
                        cleanup_error = cleanup_error or exc
                for event in (instruction_event, return_event):
                    try:
                        monitoring.register_callback(tool_id, event, None)
                    except BaseException as exc:
                        cleanup_error = cleanup_error or exc
                try:
                    monitoring.free_tool_id(tool_id)
                except BaseException as exc:
                    cleanup_error = cleanup_error or exc
            if cleanup_error is not None and primary_error is None:
                raise cleanup_error

    def _monitor_heartbeat_probe(self):
        _scan_monitor_heartbeat_probe()


def _scan_monitor_heartbeat_probe():
    """每一格結束時執行，確認 monitoring callback 仍有實際交付事件。"""
    return None


def _scan_heartbeat_violations(scan):
    """心跳沒有收到事件時，不允許以不完整觀察結果判定該格通過。"""
    return [] if scan.monitor_heartbeat_ok else ["A10:證據不足：監測失效"]


@functools.lru_cache(maxsize=8)
def _scan_return_offsets(code):
    """code object 內所有返回指令的 offset；INSTRUCTION 事件到這些 offset，等同函式即將返回。"""
    return frozenset(item.offset for item in dis.get_instructions(code)
                     if item.opname in {"RETURN_VALUE", "RETURN_CONST"})


@functools.lru_cache(maxsize=8)
def _scan_secure_proof_store_offset(code):
    """以 AST 定位安全條件敘述，再以位元組碼定位該敘述自己的儲存指令，回傳其 offset。

    INSTRUCTION 事件在指令執行之前觸發；同一指令若同時有 line 事件，line 事件先到。所以觀察到這條儲存
    指令時，安全條件已算完、儲存必定發生，中間沒有 Python 層可中斷點。不得改用「下一條指令」：
    那是 ``if not output_secured:`` 的匯合點，未安全的路徑也會經過。
    """
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    secure_name = _SCAN_SEAM_REGISTRY["qualname.secure_output"][1]
    output_name = _SCAN_SEAM_REGISTRY["local.output_secured"][1]
    functions = _scan_product_functions(tree)
    function = functions.get(secure_name)
    if function is None:
        raise AssertionError(f"觀察點名稱不存在：{secure_name}")
    statements = [node for node in ast.walk(function)
                  if isinstance(node, (ast.Assign, ast.AnnAssign))
                  and any(isinstance(target, ast.Name) and target.id == output_name
                          for target in ([node.target] if isinstance(node, ast.AnnAssign) else node.targets))]
    conditions = [node for node in statements
                  if any(isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute)
                         and call.func.attr in {"S_ISDIR", "S_ISLNK"} for call in ast.walk(node))]
    if len(conditions) != 1:
        raise AssertionError(f"安全條件敘述定位失敗：{output_name}，命中 {len(conditions)} 筆")
    statement = conditions[0]
    instructions = list(dis.get_instructions(code))
    stores = [index for index, instruction in enumerate(instructions)
              if instruction.opname in {"STORE_FAST", "STORE_DEREF"} and instruction.argval == output_name
              and instruction.positions is not None and instruction.positions.lineno == statement.lineno]
    if len(stores) != 1:
        raise AssertionError(f"安全條件 STORE_FAST 定位失敗：{output_name}，命中 {len(stores)} 筆")
    return instructions[stores[0]].offset


def _scan_secured_at_injection(scan):
    """只在 AST 指令證據與測試側實體目錄檢查都成立時回報 SECURED。"""
    proof = scan.proof_statement_observed or scan.secure_output_returned
    physical = _scan_physical_output_check(scan.output_dir, scan.created_output_identity)
    scan.physical_output_verified = bool(physical)
    scan.secure_proven = bool(proof and physical)
    return scan.secure_proven


def _scan_finalize_security_samples(flags, scan):
    """把每個注入時的 lstat 身分，與該注入之後監測到的安全敘述事件配對。"""
    samples = flags.get("security_samples", [])
    for sample in samples:
        proof_seen = sample["proof_at_injection"] or (
            scan.proof_observation_count > sample["proof_event_count"]
        )
        sample["proof_observed"] = proof_seen
        sample["secured"] = bool(proof_seen and sample["physical_verified"])
    flags["secured_observed"] = any(sample["secured"] for sample in samples)
    return flags["secured_observed"]


def _scan_physical_output_check(output_dir, created_identity):
    """注入當下由測試 lstat，核對目錄型別、建立時 inode 與 POSIX 權限。"""
    if output_dir is None or created_identity is None:
        return False
    try:
        metadata = os.lstat(output_dir)
    except OSError:
        return False
    if (not stat.S_ISDIR(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode)
            or (metadata.st_dev, metadata.st_ino) != created_identity):
        return False
    if os.name == "posix":
        return metadata.st_uid == os.geteuid() and stat.S_IMODE(metadata.st_mode) == 0o700
    return True


def _scan_capture_created_output(monkeypatch, tmp_path, flags):
    """在 Path.mkdir 建立輸出目錄的依賴邊界後，獨立保存其 inode 身分。"""
    original = Path.mkdir
    expected = Path(tmp_path) / "out"

    def mkdir(path, *args, **kwargs):
        result = original(path, *args, **kwargs)
        if Path(path) == expected and flags.get("created_output_identity") is None:
            metadata = os.lstat(path)
            flags["created_output_identity"] = (metadata.st_dev, metadata.st_ino)
        return result

    flags["expected_output_path"] = expected
    flags["capture_installed"] = True
    monkeypatch.setattr(Path, "mkdir", mkdir)


def _scan_saved_return_from_frame(point, frame):
    """由呼叫堆疊中的保存值判斷依賴結果是否已可觀察。"""
    while frame is not None:
        local = frame.f_locals
        if point == "run.output_inventory":
            outcome = local.get(_scan_seam_value("local.inventory_outcome"))
            if isinstance(outcome, dict) and _scan_seam_value("mapping.value") in outcome:
                return True
        elif point in {"run.finished_at", "run.finished_at_fallback"}:
            finished = local.get(_scan_seam_value("local.finished"))
            key = (_scan_seam_value("mapping.primary_value") if point == "run.finished_at"
                   else _scan_seam_value("mapping.fallback_value"))
            if isinstance(finished, dict) and key in finished:
                return True
        elif point == "side.cleanup":
            progress = local.get(_scan_seam_value("local.progress"))
            if progress is not None and getattr(progress, _scan_seam_value("attribute.cleanup_returned"), None) is not None:
                return True
        frame = frame.f_back
    return False


def _scan_attempts_reached(point, attempt, frame):
    """第二次以後的注入當下，補做所屬那一組的嘗試計數是否已到達補做的 attempt（事實，不看位置）：
    列冊看 inventory_outcome["attempts"]、主來源看 finished["primary_attempts"]、fallback 看
    finished["fallback_attempts"]（產品在進入依賴前寫入）。只有計數到達，補做才算已經開始。"""
    while frame is not None:
        local = frame.f_locals
        if point == "run.output_inventory":
            outcome = local.get(_scan_seam_value("local.inventory_outcome"))
            if isinstance(outcome, dict):
                return _scan_product_mapping(outcome, "mapping.attempts", 0) >= attempt
        elif point in {"run.finished_at", "run.finished_at_fallback"}:
            finished = local.get(_scan_seam_value("local.finished"))
            if isinstance(finished, dict):
                key = "mapping.primary_attempts" if point == "run.finished_at" else "mapping.fallback_attempts"
                return _scan_product_mapping(finished, key, 0) >= attempt
        frame = frame.f_back
    return False


def _scan_saved_return(scan, point):
    """由保存的返回值判斷依賴結果是否已可觀察，不讀取獨立 returned 旗標。"""
    return _scan_saved_return_from_frame(point, scan.injection_frame)


def _scan_saved_return_violations(scan, captured):
    """從注入堆疊與 run state 收集違規內容、attempt 與預期報告事件。"""
    violations = []
    frame = scan.injection_frame
    while frame is not None:
        outcome = _scan_product_local(frame, "local.inventory_outcome")
        if isinstance(outcome, dict) and _scan_seam_value("mapping.value") in outcome:
            value = outcome[_scan_seam_value("mapping.value")]
            if isinstance(value, tuple) and len(value) == 2 and bool(value[1]):
                violations.append({
                    "point": "run.output_inventory", "round": None, "side": None,
                    "attempt": _scan_product_mapping(outcome, "mapping.attempts", 1),
                    "kind": "value", "verdict": "INFRA_ERROR",
                    "reason_code": "HARNESS_SUITE_INFRA_ERROR", "content_kind": "inventory",
                    "content": {"error": bool(value[1]), "files": _scan_freeze(value[0])},
                })
        frame = frame.f_back
    state = captured.get(_scan_seam_value("local.state"))
    if state is not None:
        for (round_number, side_label), progress in getattr(state, _scan_seam_value("attribute.sides")).items():
            returned = getattr(progress, _scan_seam_value("attribute.cleanup_returned"), None)
            if returned:
                violations.append({
                    "point": "side.cleanup_result", "round": round_number, "side": side_label,
                    "attempt": getattr(progress, _scan_seam_value("attribute.cleanup_attempts"), 1),
                    "kind": "value", "verdict": "INFRA_ERROR",
                    "reason_code": "HARNESS_RELEASE_UNCONFIRMED", "content_kind": "cleanup",
                    "content": _scan_freeze(returned),
                })
    unique = []
    seen = set()
    for item in violations:
        marker = _scan_freeze(item)
        if marker not in seen:
            seen.add(marker)
            unique.append(item)
    return unique


def _line_text(lineno):
    return linecache.getline(_AB_RUNNER_CODE_FILE, lineno).strip()


def _scan_return_redo_requirement(scan):
    """辨認未保存返回值的依賴中斷，供不變式 9 要求恰好一次補做。"""
    frame = scan.injection_frame
    if frame is None:
        return None
    name = frame.f_code.co_qualname
    text = _line_text(frame.f_lineno)
    if name == _scan_seam_value("qualname.call_inventory") and _scan_anchor_near_frame(
            frame, "anchor.inventory_call"):
        outcome = _scan_product_local(frame, "local.inventory_outcome") or {}
        if _scan_product_mapping(outcome, "mapping.attempts", 0) \
                and not _scan_saved_return(scan, "run.output_inventory"):
            return "run.output_inventory", None, None, 2
    if name == _scan_seam_value("qualname.record_finished_at"):
        finished = _scan_product_local(frame, "local.finished") or {}
        if _scan_anchor_near_frame(frame, "anchor.finished_primary") \
                and _scan_product_mapping(finished, "mapping.primary_attempts", 0) \
                and not _scan_saved_return(scan, "run.finished_at"):
            return "run.finished_at", None, None, 2
        if _scan_anchor_near_frame(frame, "anchor.finished_fallback") \
                and _scan_product_mapping(finished, "mapping.fallback_attempts", 0) \
                and not _scan_saved_return(scan, "run.finished_at_fallback"):
            return "run.finished_at_fallback", None, None, 2
    if name == _scan_seam_value("qualname.stage_cleanup"):
        progress = _scan_product_local(frame, "local.progress")
        if progress is not None and getattr(progress, _scan_seam_value("attribute.cleanup_attempts")) \
                and not _scan_saved_return(scan, "side.cleanup"):
            return ("side.cleanup", getattr(progress, _scan_seam_value("attribute.round")),
                    getattr(progress, _scan_seam_value("attribute.label")), 2)
    context = ab_runner._EVENT_CONTEXT.get()
    if context is not None and context[2] in {
        "run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup",
    } and context[3] < 2 and not _scan_saved_return(scan, context[2]):
        return context[2], context[0], context[1], context[3] + 1
    return None


def _scan_anchor_near_frame(frame, registry_key):
    """只用登錄的唯一文字錨點辨認目前外層依賴呼叫。"""
    kind, anchor, owner = _SCAN_SEAM_REGISTRY[registry_key]
    if kind != "text_anchor" or frame.f_code.co_qualname != owner:
        return False
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8").splitlines()
    start = frame.f_lineno - 1
    return anchor in "\n".join(source[start:min(start + 10, len(source))])


def _line_locator(qualname, lineno, span):
    """以內容定位一行：(函式, 去掉前後空白的原文, 同一函式內第幾次出現)。"""
    text = _line_text(lineno)
    first, last = span
    occurrence = sum(1 for number in range(first, lineno + 1) if _line_text(number) == text)
    return qualname, text, occurrence


def _capture_events_with_objects(monkeypatch):
    """在 journal 的 append 提交點保存事件 identity 與完整來源鍵。"""
    calls = []
    original = ab_runner._EventJournal.emit

    class CapturedEvents(list):
        def append(self, event):
            super().append(event)
            calls.append((event, event.get("point"), event.get("kind"),
                          event.get("_exception"), event.get("_source_key")))

    def emit(journal, point, *args, **kwargs):
        if not isinstance(journal.events, CapturedEvents):
            journal.events = CapturedEvents(journal.events)
        return original(journal, point, *args, **kwargs)

    monkeypatch.setattr(ab_runner._EventJournal, "emit", emit)
    return calls


def _committed(calls, events):
    committed = {}
    for event, point, kind, exception, source_key in calls:
        if not any(stored is event for stored in events):
            continue
        if (event.get("point") == point and event.get("kind") == kind
                and event.get("_source_key") == source_key):
            committed[id(event)] = (event, exception, source_key)
    return committed


def _object_event_counts(calls, events, objects):
    committed = _committed(calls, events)
    return [sum(1 for _event, exception, _key in committed.values() if exception is item) for item in objects]


def _source_event_counts(calls, events):
    counts = {}
    for event, _exception, key in _committed(calls, events).values():
        if key is not None and event["verdict"] == "FAIL" and event["kind"] in {"finding", "finding_backfill"}:
            counts[key] = counts.get(key, 0) + 1
    return counts


_REPORT_REQUIRED_TYPES = {
    "schema_version": int, "events": list, "decision": dict, "ab_manifest_sha256": str,
    "run_id": str, "layer": str, "platform": str, "stage": str, "contract_revision": str,
    "case_list_sha256": str, "case_lock_sha256": str, "required_cases_sha256": str,
    "required_case_set": str, "case_ids": list, "stage3_context": (dict, type(None)),
    "files": list, "tools": list, "tool_revision": (str, type(None)),
    "tools_stage3_tree_sha256": (str, type(None)), "dut": dict, "authorization": dict,
    "endpoint": (str, type(None)), "host": dict, "harness_identity": dict,
    "not_before": (int, type(None)), "sides": list, "rounds": list,
    "product_failures": list, "baseline_failures": list, "unverified_failures": list,
    "safety_violations": list, "safety_findings": list, "verdict": str,
    "reason_code": (str, type(None)), "started_at": str, "finished_at": str, "notes": list,
}
_REPORT_EVENT_REQUIRED_TYPES = {
    "seq": int, "kind": str, "point": str, "round": (int, type(None)), "side": (str, type(None)),
    "attempt": int, "verdict": (str, type(None)), "reason_code": (str, type(None)), "stop": str,
    "cause_seq": (int, type(None)), "exception_type": (str, type(None)),
}


def _scan_report_sample(**overrides):
    """建立符合現有產品報告欄位型別的最小樣本，再由個別測試注入單一缺陷。"""
    report = {}
    for name, expected in _REPORT_REQUIRED_TYPES.items():
        options = expected if isinstance(expected, tuple) else (expected,)
        if type(None) in options:
            report[name] = None
        elif list in options:
            report[name] = []
        elif dict in options:
            report[name] = {}
        elif str in options:
            report[name] = ""
        elif int in options:
            report[name] = 2 if name == "schema_version" else 1
        else:
            raise AssertionError(f"報告樣本沒有型別工廠：{name} {expected!r}")
    report.update({"schema_version": 2, "verdict": "ABORTED", **overrides})
    return report


def _scan_report_event(point, *, kind="value", attempt=1, verdict="INFRA_ERROR", **overrides):
    event = {
        "seq": 1, "kind": kind, "point": point, "round": None, "side": None,
        "attempt": attempt, "verdict": verdict, "reason_code": "HARNESS_SUITE_INFRA_ERROR",
        "stop": "none", "cause_seq": None, "exception_type": None,
    }
    event.update(overrides)
    return event


def _scan_report_completeness(report):
    """依產品 _build_report 與現有 v2 報告測試核對必要欄位、值域及型別。"""
    if not isinstance(report, dict):
        return False
    for name, expected in _REPORT_REQUIRED_TYPES.items():
        if name not in report or not isinstance(report[name], expected):
            return False
    if isinstance(report["schema_version"], bool) or report["schema_version"] != 2:
        return False
    if report["verdict"] not in ab_runner.VERDICT_PRECEDENCE:
        return False
    for key in ("events", "files", "tools", "sides", "rounds", "product_failures", "baseline_failures",
                "unverified_failures", "safety_violations", "safety_findings", "notes", "case_ids"):
        if not isinstance(report[key], list):
            return False
    for event in report["events"]:
        if not isinstance(event, dict):
            return False
        for name, expected in _REPORT_EVENT_REQUIRED_TYPES.items():
            if name not in event or not isinstance(event[name], expected):
                return False
        if isinstance(event["seq"], bool) or event["seq"] < 1:
            return False
        if isinstance(event["attempt"], bool) or event["attempt"] < 1:
            return False
        if event["verdict"] is not None and event["verdict"] not in ab_runner.VERDICT_PRECEDENCE:
            return False
        allowed_event_keys = set(_REPORT_EVENT_REQUIRED_TYPES) | {"exit_code"}
        if set(event) - allowed_event_keys:
            return False
        if "exit_code" in event and (event["exception_type"] != "SystemExit"
                                     or event["exit_code"] is not None and type(event["exit_code"]) is not int):
            return False
    return True


def _scan_report_projection_matches(event, report_events):
    rows = [row for row in report_events if row.get("seq") == event.get("seq")]
    if len(rows) != 1:
        return False
    public_fields = set(_REPORT_EVENT_REQUIRED_TYPES) | {"exit_code"}
    return all(rows[0].get(key) == value for key, value in event.items() if key in public_fields)


def _scan_saved_violation_matches(saved, report):
    """保存違規須對上正確 attempt、value 事件及報告中的實際內容。"""
    events = report.get("events") if isinstance(report, dict) else None
    if not isinstance(events, list):
        return False
    candidates = [
        event for event in events
        if isinstance(event, dict)
        and event.get("point") == saved["point"]
        and event.get("round") == saved["round"]
        and event.get("side") == saved["side"]
        and event.get("attempt") == saved["attempt"]
        and event.get("kind") == saved["kind"]
        and event.get("verdict") == saved["verdict"]
        and event.get("reason_code") == saved["reason_code"]
    ]
    if len(candidates) != 1:
        return False
    if saved["content_kind"] == "inventory":
        return _scan_freeze(report.get("files")) == saved["content"]["files"]
    if saved["content_kind"] == "cleanup":
        sides = report.get("sides")
        if not isinstance(sides, list):
            return False
        rows = [row for row in sides if isinstance(row, dict)
                and row.get("round") == saved["round"] and row.get("label") == saved["side"]]
        return (len(rows) == 1
                and _scan_freeze(rows[0].get("cleanup_violations")) == saved["content"])
    return False


# ---- 整條路徑的逐行注入掃描（2026-12-03 第 12 輪追加，OD-112） ------------------------------------------


def _scan_flag_after_return(monkeypatch, module, name, flags, predicate):
    """包裝產生已核實 FAIL 的依賴：一返回且回傳值帶已核實的 FAIL 來源就立旗標。"""
    original = getattr(module, name)

    def wrapped(*args, **kwargs):
        value = original(*args, **kwargs)
        if predicate(args, kwargs, value):
            flags["verified_fail"] = True
        return value

    monkeypatch.setattr(module, name, wrapped)


def _scan_install_fail_flags(monkeypatch, flags, captured):
    def side_verified(label, round_number):
        state = captured.get(_scan_seam_value("local.state"))
        sides = getattr(state, _scan_seam_value("attribute.sides"), {}) if state is not None else {}
        progress = sides.get((round_number, label))
        return (progress is not None
                and getattr(progress, _scan_seam_value("attribute.identity_verified"), False))

    def active_round(kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        return kwargs.get("round") if kwargs.get("round") is not None else (context[0] if context else None)

    def side_findings(_args, kwargs, value):
        label = str(kwargs.get("side", "")).upper()
        round_number = active_round(kwargs)
        verified = side_verified(label, round_number)
        return (verified and bool(value.get("safety_violations"))
                or label == "B" and verified and bool(value.get("failures")))

    def diff_safety(_args, kwargs, value):
        round_number = active_round(kwargs)
        return (isinstance(value, dict) and bool(value.get("safety_violations")) and round_number is not None
                and side_verified("A", round_number) and side_verified("B", round_number))

    def t7_rows(_args, kwargs, value):
        round_number = active_round(kwargs)
        if not value or round_number is None:
            return False
        return any(isinstance(row, dict) and row.get("side") in {"a", "b"}
                   and side_verified(row["side"].upper(), round_number) for row in value)

    _scan_flag_after_return(monkeypatch, ab_diff, "collect_side_findings", flags, side_findings)
    _scan_flag_after_return(monkeypatch, ab_diff, "diff_l15", flags, diff_safety)
    _scan_flag_after_return(monkeypatch, ab_verdict, "collect_product_failures", flags, t7_rows)


def _scan_scenario_pass(tmp_path, monkeypatch):
    return _env(tmp_path)


def _scan_scenario_side_product(tmp_path, monkeypatch):
    return _env(tmp_path, b_product_fail_rounds=(1,))


def _scan_scenario_comparison_safety(tmp_path, monkeypatch):
    return _r11_01_env(tmp_path, monkeypatch, "diff-safety")


def _scan_scenario_dependency_g(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _inject_exception_at(monkeypatch, env, "verdict.combine", RuntimeError("scan dependency G"), round_number=1)
    return env


def _scan_scenario_cleanup_failure(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _inject_exception_at(monkeypatch, env, "dut.cleanup_instance", OSError("scan cleanup failure"),
                         round_number=1, side_label="B")
    return env


def _scan_scenario_saved_return_violation(
    tmp_path, monkeypatch, *, inventory_error=True, on_inventory=None, inventory_files=None,
):
    """列冊與 cleanup 首次正常返回違規，若重做則後續返回成功值。"""
    from tools.stage3 import dut_state

    env = _env(tmp_path)
    original_inventory = ab_runner._output_files
    inventory_calls = {"count": 0}
    saved_return_calls = {"run.output_inventory": [], "side.cleanup": []}

    def inventory_then_recover(*args, **kwargs):
        inventory_calls["count"] += 1
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.output_inventory":
            saved_return_calls["run.output_inventory"].append(context[3])
        files, _error = (original_inventory(*args, **kwargs) if inventory_files is None
                         else (list(inventory_files), inventory_error))
        if inventory_calls["count"] == 1:
            if on_inventory is not None:
                on_inventory(files)
            return files, inventory_error
        return files, False

    monkeypatch.setattr(ab_runner, "_output_files", inventory_then_recover)
    original_cleanup = dut_state.cleanup_instance
    cleanup_calls = {"count": 0}

    def cleanup_then_recover(instance, *args, **kwargs):
        cleanup_calls["count"] += 1
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "side.cleanup":
            saved_return_calls["side.cleanup"].append(context[3])
        violations = original_cleanup(instance, *args, **kwargs)
        if cleanup_calls["count"] == 1:
            return [*violations, "run dir cleanup failed"]
        return []

    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_then_recover)
    env._r16_saved_return_calls = saved_return_calls
    return env


def _scan_scenario_report_write(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _fail_jsonio_os(monkeypatch, "replace", OSError(errno.ENOSPC, "scan report write"), attempts={1})
    return env


# 情境：全 PASS、單側已核實產品 FAIL、比較區 safety FAIL、依賴拋 G（combine）、cleanup 失敗、報告第 1 次
# 寫入失敗。後四者都帶已核實的 B 產品 FAIL，讓「注入前已核實的 FAIL 不遺失」在各段都有約束力。
_SCAN_SCENARIOS = {
    "all-pass": _scan_scenario_pass,
    "side-product-fail": _scan_scenario_side_product,
    "comparison-safety-fail": _scan_scenario_comparison_safety,
    "dependency-g": _scan_scenario_dependency_g,
    "cleanup-failure": _scan_scenario_cleanup_failure,
    "saved-return-violation": _scan_scenario_saved_return_violation,
    "report-first-write-fails": _scan_scenario_report_write,
}


# 外部依賴上限依設計稿 §3.3、§3.4、§3.8、§5 與 2026-12-04 裁決推導。
# 每列含次數、輪／側範圍、attempt 範圍、是否逐 attempt 計數、依據及一個固定超限樣本。
def _dependency_limit(limit, negative, basis, *, rounds=(None,), sides=(None,), attempts=(1,),
                      per_attempt=False, per_argument=False, retry_on_interrupt=False):
    return {"limit": limit, "negative": negative, "basis": basis, "rounds": rounds,
            "sides": sides, "attempts": attempts, "per_attempt": per_attempt,
            "per_argument": per_argument, "retry_on_interrupt": retry_on_interrupt}


_DEPENDENCY_CALL_LIMITS = {
    "run.manifest_load": _dependency_limit(1, (None, None, 1, 2), "§5：manifest 在 run 前載入"),
    "run.boot_ticks": _dependency_limit(1, (None, None, 1, 2), "設計 §5：啟動觀測每次 run 一次"),
    "run.bundle_tree": _dependency_limit(1, (None, "A", 1, 2), "設計 §5：每側凍結輸入樹一次",
                                         sides=("A", "B"), attempts=(1, 2)),
    "run.context_copy": _dependency_limit(1, (None, None, 1, 2), "設計 §5：候選 context 複製每次 run 一次"),
    "run.default_probe": _dependency_limit(1, (None, None, 1, 2), "設計 §5：probe 解析每次 run 一次"),
    "run.finished_at": _dependency_limit(2, (None, None, 1, 2), "OD-112 2026-12-04：未觀察到主來源返回時補做一次",
                                          attempts=(1, 2), retry_on_interrupt=True),
    "run.finished_at_fallback": _dependency_limit(2, (None, None, 1, 2), "OD-112 2026-12-04：未觀察到 fallback 返回時補做一次",
                                                   attempts=(1, 2), retry_on_interrupt=True),
    "run.harness_identity": _dependency_limit(1, (None, None, 1, 2), "設計 §5：harness 身分每次 run 一次"),
    "run.identity_projection": _dependency_limit(1, (None, None, 1, 2), "設計 §5：身分投影每次 run 一次"),
    "run.output_inventory": _dependency_limit(2, (None, None, 1, 2), "OD-112 2026-12-04：未觀察到列冊返回時補做一次",
                                               attempts=(1, 2), retry_on_interrupt=True),
    "run.round_results_projection": _dependency_limit(1, (None, None, 1, 2), "OD-112 I9：輪結果投影至多一次"),
    "run.runtime_tree": _dependency_limit(1, (None, "A", 1, 2), "設計 §5：每側 runtime 樹一次",
                                           sides=("A", "B"), attempts=(1, 2)),
    "run.started_at": _dependency_limit(1, (None, None, 1, 2), "設計 §5：開始時間主來源至多一次"),
    "run.started_at_fallback": _dependency_limit(1, (None, None, 1, 2), "設計 §5：開始時間 fallback 至多一次"),
    "run.tool_revision": _dependency_limit(1, (None, None, 1, 2), "設計 §5：tool revision 每次 run 一次"),
    "run.verify_frozen": _dependency_limit(1, (None, None, 1, 2), "設計 §5：全域凍結檢查一次"),
    "run.report_attempt": _dependency_limit(2, (None, None, 1, 3), "設計 §3.8／§5：報告最多兩次嘗試",
                                              attempts=(1, 2)),
    "run.report_build": _dependency_limit(1, (None, None, 1, 2), "設計 §3.8：每次報告嘗試建構一次",
                                           attempts=(1, 2), per_attempt=True),
    "run.report_dumps": _dependency_limit(1, (None, None, 1, 2), "設計 §3.8：每次報告嘗試序列化一次",
                                           attempts=(1, 2), per_attempt=True),
    "run.result_projection": _dependency_limit(1, (None, None, 1, 2), "設計 §3.8：每次報告嘗試投影一次",
                                                attempts=(1, 2), per_attempt=True),
    "run.result_reduce": _dependency_limit(1, (None, None, 1, 2), "設計 §5：每次報告嘗試主 reducer 一次",
                                            attempts=(1, 2), per_attempt=True),
    "run.result_reduce_fallback": _dependency_limit(1, (None, None, 1, 2), "設計 §5：每次報告嘗試 fallback 一次",
                                                     attempts=(1, 2), per_attempt=True),
    "run.report_atomic_write": _dependency_limit(1, (None, None, 1, 2), "設計 §3.8／§5：每次報告嘗試寫入一次",
                                                  attempts=(1, 2), per_attempt=True),
    "round.required_cases": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪 required cases 一次",
                                               rounds=(1, 2)),
    "round.load_registered": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪變更列冊一次",
                                                rounds=(1, 2)),
    "round.case_changes": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪 case 變更投影一次",
                                              rounds=(1, 2)),
    "round.diff_l15": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪 diff 一次", rounds=(1, 2)),
    "round.collect_product_failures": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪 T7 收集一次",
                                                         rounds=(1, 2)),
    "round.combine": _dependency_limit(1, (1, None, 1, 2), "設計 §3.5：每輪 combine 一次", rounds=(1, 2)),
    "side.started_at": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側開始時間一次",
                                          rounds=(1, 2), sides=("A", "B")),
    "side.finished_at": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側結束時間一次",
                                           rounds=(1, 2), sides=("A", "B")),
    "side.release_match_paths": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：已進入收尾呼叫不得重做",
                                                    rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.snapshot": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：已進入收尾呼叫不得重做",
                                        rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.verify_released": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：已進入收尾呼叫不得重做",
                                               rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.cleanup": _dependency_limit(2, (1, "A", 1, 4),
                                       "第 14 輪第 4 項：外部 cleanup 實際呼叫最多 2 次（第二次只補償呼叫中被中斷，依賴可重入）；"
                                       "第 20 輪：包裝嘗試序號為 1 加故障模型的兩個中斷（進入前被打斷的嘗試不消耗外部呼叫），"
                                       "所以 attempt 範圍是 1～3",
                                       rounds=(1, 2), sides=("A", "B"), attempts=(1, 2, 3),
                                       retry_on_interrupt=True),
    "side.post_bundle_tree": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：已進入收尾呼叫不得重做",
                                                rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.post_runtime_tree": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：已進入收尾呼叫不得重做",
                                                 rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.verify_frozen": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側凍結檢查一次",
                                             rounds=(1, 2), sides=("A", "B")),
    "side.pre_bundle_tree": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側前置 bundle tree 一次",
                                               rounds=(1, 2), sides=("A", "B")),
    "side.pre_runtime_tree": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側前置 runtime tree 一次",
                                                rounds=(1, 2), sides=("A", "B")),
    "side.fresh_instance": _dependency_limit(1, (1, "A", 1, 2), "§3.3／R10-02：instance 建立所有權一次",
                                              rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.verify_clean": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側 clean 驗證一次",
                                            rounds=(1, 2), sides=("A", "B")),
    "side.suite": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側 suite 執行一次",
                                     rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "side.verify_identity": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.3：每側身分驗證一次",
                                               rounds=(1, 2), sides=("A", "B")),
    "side.collect_findings": _dependency_limit(2, (1, "A", 1, 3), "設計 §3.3：單側只讀收集最多兩次",
                                                rounds=(1, 2), sides=("A", "B"), attempts=(1, 2)),
    "run.runtime_digest": _dependency_limit(1, (None, "A", 1, 2), "設計 §3.8：每份報告每側 runtime digest 一次",
                                             sides=("A", "B"), attempts=(1, 2), per_attempt=True),
    "run.reason_code_lookup": _dependency_limit(
        1, (None, None, 1, 2, ("point", "CODE")), "設計 §3.8：每個受控例外接點與原因碼查 registry 一次",
        rounds=(None, 1, 2), sides=(None, "A", "B"), attempts=(1, 2), per_argument=True,
    ),
    "side.probe": _dependency_limit(
        "release_poll_bound", (1, "A", 1, 2, ("pid_alive", "pid:1")),
        "設計 §3.4：依 timeout_s／poll_s 計算每側釋放輪詢的 probe 上限",
        rounds=(1, 2), sides=("A", "B"), attempts=(1, 2),
        per_argument=True,
    ),
    "run.output_file_hash": _dependency_limit(
        1, (None, "A", 1, 2, "same-file"), "設計 §3.8／OD-112：每個列冊 attempt 的檔案雜湊一次",
        rounds=(None, 1, 2), sides=(None, "A", "B"), attempts=(1, 2),
        per_attempt=True, per_argument=True,
    ),
    "run.report_file_hash": _dependency_limit(
        1, (1, "A", 1, 2, "same-file"), "設計 §3.8：每個報告檔案雜湊一次",
        rounds=(1, 2), sides=("A", "B"), attempts=(1, 2), per_attempt=True, per_argument=True,
    ),
    "run.timestamp_fallback": _dependency_limit(
        1, (None, None, 1, 2, "run.started_at"), "設計 §5：主時間來源內部 UTC fallback 至多一次",
        per_argument=True,
    ),
    "side.timestamp_fallback": _dependency_limit(
        1, (1, "A", 1, 2, "side.started_at"), "設計 §3.3：單側時間來源內部 UTC fallback 至多一次",
        rounds=(1, 2), sides=("A", "B"), per_argument=True,
    ),
    "side.release_outcome": _dependency_limit(1, (1, "A", 1, 2), "設計 §3.4：每側 release outcome 一次",
                                               rounds=(1, 2), sides=("A", "B")),
}

_EXTERNAL_CALL_SITE_POINTS = {
    "ab_manifest.load_manifest": ("run.manifest_load",),
    "ab_manifest.verify_frozen": ("run.verify_frozen", "side.verify_frozen"),
    "ab_manifest.bundle_tree_sha256": ("run.bundle_tree", "side.pre_bundle_tree", "side.post_bundle_tree"),
    "ab_manifest.runtime_tree_sha256": ("run.runtime_tree", "side.pre_runtime_tree", "side.post_runtime_tree"),
    "ab_manifest.required_cases": ("round.required_cases",),
    "ab_manifest.runtime_digest": ("run.runtime_digest",),
    "ab_verdict.load_registered_changes": ("round.load_registered",),
    "ab_verdict.case_changes": ("round.case_changes",),
    "ab_verdict.collect_product_failures": ("round.collect_product_failures",),
    "ab_verdict.combine": ("round.combine",),
    "release_check.CheckOutcome": ("side.release_outcome",),
    "release_check.boot_ticks_now": ("run.boot_ticks",),
    "release_check.default_probe": ("run.default_probe",),
    "release_check.snapshot_from_endpoints": ("side.snapshot",),
    "release_check.verify_released": ("side.verify_released",),
    "reason_codes._load_registry": ("run.reason_code_lookup",),
    "jsonio.sha256_file": ("run.output_file_hash", "run.report_file_hash"),
    "jsonio.utc_now_iso": ("run.started_at_fallback", "run.finished_at_fallback",
                           "run.timestamp_fallback", "side.timestamp_fallback"),
    "jsonio.dumps_report": ("run.report_dumps",),
    "jsonio.atomic_write_text": ("run.report_atomic_write",),
    "suites.release_match_paths": ("side.release_match_paths",),
    "suites.run_side": ("side.suite",),
    "suites.verify_run_identity": ("side.verify_identity",),
    "dut_state.cleanup_instance": ("side.cleanup",),
    "dut_state.fresh_instance": ("side.fresh_instance",),
    "dut_state.verify_clean": ("side.verify_clean",),
    "ab_diff.diff_l15": ("round.diff_l15",),
    "ab_diff.collect_side_findings": ("side.collect_findings",),
}
_PASSED_CALLABLE_ARGUMENT_POINTS = {
    ("ab_manifest.verify_frozen", "run"): ("run.verify_frozen", "side.verify_frozen"),
    ("dut_state.verify_clean", "run"): ("side.verify_clean",),
    ("dut_state.verify_clean", "clock"): ("side.verify_clean",),
    ("dut_state.verify_clean", "sleep"): ("side.verify_clean",),
    ("release_check.snapshot_from_endpoints", "clock"): ("side.snapshot",),
    ("release_check.verify_released", "probe"): ("side.verify_released", "side.probe"),
    ("release_check.verify_released", "clock"): ("side.verify_released",),
    ("release_check.verify_released", "sleep"): ("side.verify_released",),
    ("suites.run_side", "run"): ("side.suite",),
    ("suites.run_side", "spawn"): ("side.suite",),
    ("suites.run_side", "now"): ("side.suite",),
    ("suites.run_side", "probe"): ("side.suite",),
    ("suites.run_side", "clock"): ("side.suite",),
}
_SCANNER_GENERATED_DEPENDENCY_POINTS = {
    "run.report_attempt", "run.result_reduce", "run.result_reduce_fallback", "run.report_build",
    "run.report_dumps", "run.result_projection", "run.report_atomic_write", "side.collect_findings",
}


# 一次報告嘗試的各階段 scope：任一階段有例外逸出即該次嘗試失敗（第一次投影 run.result_reduce 失敗後
# 由 fallback 接手，不算整次嘗試失敗，所以不在清單內）。
_REPORT_ATTEMPT_SCOPES = frozenset({
    "run.report_backfill", "run.result_reduce_fallback", "run.report_build", "run.report_dumps",
    "run.result_projection", "run.report_atomic_write",
})


def _scan_install_report_attempt_observer(monkeypatch, flags):
    """獨立觀察每次報告嘗試的成敗：包住 _event_scope，報告階段 scope 以例外結束就依 attempt 記失敗。

    觀察來源不是產品的旗標、notes 或 journal；組裝（含 state.side_results() 的引數求值）、序列化、投影、
    寫入任一階段的例外都經過各自的 scope。成功由寫入包裝在報告實際寫完時記錄。
    """
    original = ab_runner._event_scope

    @contextlib.contextmanager
    def observed_scope(round_number, side_label, phase, attempt=1):
        with original(round_number, side_label, phase, attempt):
            try:
                yield
            except BaseException:
                if phase in _REPORT_ATTEMPT_SCOPES:
                    flags["report_attempt_results"][attempt] = False
                raise

    monkeypatch.setattr(ab_runner, "_event_scope", observed_scope)


def _scan_prepare(tmp_path, monkeypatch, scenario):
    from tools.stage3 import dut_state, jsonio, reason_codes

    flags = {"verified_fail": False, "renamed": False, "instances": [], "cleaned": [],
             "dependency_calls": [], "dependency_interrupts": [], "report_attempts": set(),
             "report_attempt_results": {}, "successful_replacements": [],
             "return_redos": [], "return_attempts": [], "saved_return_violations": [],
             "capture_installed": False, "state_capture_installed": False,
             "dependency_capture_installed": False, "created_output_identity": None}
    env = (_SCAN_SCENARIOS.get(scenario) or _HSCAN_SCENARIOS[scenario])(tmp_path, monkeypatch)
    if hasattr(env, "_r16_saved_return_calls"):
        flags["saved_return_calls"] = env._r16_saved_return_calls
    flags["release_poll_limit"] = math.ceil(env.m.release.timeout_s / env.m.release.poll_s) + 1
    captured = _capture_run_state(monkeypatch)
    flags["state_capture_installed"] = True
    _scan_capture_created_output(monkeypatch, tmp_path, flags)
    modules = {
        "ab_diff": ab_diff, "ab_manifest": ab_manifest, "ab_verdict": ab_verdict,
        "dut_state": dut_state, "jsonio": jsonio, "reason_codes": reason_codes,
        "release_check": release_check, "suites": suites,
    }
    directly_counted = {
        "ab_diff.collect_side_findings", "jsonio.dumps_report", "jsonio.atomic_write_text",
    }
    wrapped_points = {point for points in _EXTERNAL_CALL_SITE_POINTS.values() for point in points}
    wrapped_ids = set()

    def direct_point(name, context, caller):
        context_point = context[2] if context is not None else None
        if name == "jsonio.sha256_file":
            return "run.output_file_hash" if context_point == "run.output_inventory" else "run.report_file_hash"
        if name == "jsonio.utc_now_iso":
            if context_point in {"run.started_at_fallback", "run.finished_at_fallback"}:
                return context_point
            if context_point in {"run.started_at", "run.finished_at"}:
                return "run.timestamp_fallback"
            if context_point in {"side.started_at", "side.finished_at"}:
                return "side.timestamp_fallback"
            return "run.finished_at_fallback"
        if name == "ab_manifest.runtime_digest":
            return "run.runtime_digest"
        if name == "reason_codes._load_registry":
            return "run.reason_code_lookup"
        if name == "release_check.CheckOutcome":
            return "side.release_outcome"
        if name == "ab_diff.collect_side_findings":
            return "side.collect_findings"
        if context_point in _DEPENDENCY_CALL_LIMITS:
            return context_point
        return _EXTERNAL_CALL_SITE_POINTS[name][0]

    for external_name in _EXTERNAL_CALL_SITE_POINTS:
        if external_name in directly_counted:
            continue
        module_name, attr_name = external_name.split(".", 1)
        module = modules[module_name]
        original_external = getattr(module, attr_name)

        def make_external_wrapper(name, original):
            def wrapped(*args, **kwargs):
                context = ab_runner._EVENT_CONTEXT.get()
                caller = sys._getframe(1)
                point = direct_point(name, context, caller)
                rule = _DEPENDENCY_CALL_LIMITS[point]
                round_number, side_label, attempt = (context[0], context[1], context[3]) \
                    if context else (None, None, 1)
                if name == "ab_manifest.runtime_digest":
                    side_result = caller.f_locals.get("result")
                    side_label = getattr(side_result, "label", None)
                    round_number = getattr(side_result, "round", None)
                elif name in {"ab_manifest.bundle_tree_sha256", "ab_manifest.runtime_tree_sha256"} \
                        and point in {"run.bundle_tree", "run.runtime_tree"}:
                    # run.* tree 事件保持既有全域 scope；呼叫 attempt 1/2 對應 manifest 的 A/B 順序。
                    side_label = {1: "A", 2: "B"}.get(attempt)
                elif name == "jsonio.sha256_file" and point == "run.report_file_hash":
                    side_frame = caller.f_back
                    side_result = side_frame.f_locals.get("result") if side_frame is not None else None
                    side_label = getattr(side_result, "label", None)
                    round_number = getattr(side_result, "round", None)
                if rule["rounds"] == (None,):
                    round_number = None
                if rule["sides"] == (None,):
                    side_label = None
                if rule["attempts"] == (1,):
                    attempt = 1
                extra = None
                if name == "jsonio.sha256_file":
                    extra = str(args[0]) if args else "missing-path"
                    if point == "run.output_file_hash" and args:
                        parts = Path(args[0]).parts
                        for part in parts:
                            match = re.fullmatch(r"r(\d+)-([AB])", part)
                            if match:
                                round_number, side_label = int(match.group(1)), match.group(2)
                                break
                elif name == "jsonio.utc_now_iso":
                    extra = context[2] if context is not None else None
                elif name == "reason_codes._load_registry":
                    extra = (context[2] if context else None, caller.f_locals.get("code"))
                elif name == "ab_manifest.runtime_digest":
                    extra = side_label
                direct_t6_entry = (caller.f_code.co_filename == _AB_RUNNER_CODE_FILE
                                   or caller.f_code.co_qualname.endswith(".counted"))
                if point in wrapped_points and direct_t6_entry:
                    flags["dependency_calls"].append((point, round_number, side_label, attempt, extra))
                return original(*args, **kwargs)
            return wrapped

        wrapper = make_external_wrapper(external_name, original_external)
        wrapped_ids.add(id(wrapper))
        monkeypatch.setattr(module, attr_name, wrapper)

    original_safe_probe = release_check._safe_probe

    class CountedProbe:
        def __init__(self, wrapped):
            self._wrapped = wrapped

        def __getattr__(self, method):
            callback = getattr(self._wrapped, method)

            def invoke(*args, **kwargs):
                context = ab_runner._EVENT_CONTEXT.get()
                if context is not None and context[2] in {"side.verify_released", "side.suite"}:
                    target = repr(args if args else kwargs)
                    flags["dependency_calls"].append(
                        ("side.probe", context[0], context[1], context[3], (method, target)),
                    )
                return callback(*args, **kwargs)
            return invoke

    def count_probe(probe, method, *args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        wrapped_probe = (CountedProbe(probe) if context is not None
                         and context[2] in {"side.verify_released", "side.suite"} else probe)
        return original_safe_probe(wrapped_probe, method, *args, **kwargs)

    monkeypatch.setattr(release_check, "_safe_probe", count_probe)

    original_dependency = ab_runner._call_dependency

    def count_dependency(state, point, function, *args, **kwargs):
        def counted(*inner_args, **inner_kwargs):
            try:
                return function(*inner_args, **inner_kwargs)
            finally:
                if point not in wrapped_points:
                    flags["dependency_calls"].append((point, kwargs.get("round"), kwargs.get("side"),
                                                       kwargs.get("attempt", 1)))

        outcome = original_dependency(state, point, counted, *args, **kwargs)
        if point in {"run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup"}:
            interrupted = (not outcome[0] and isinstance(outcome[1], BaseException)
                           and not isinstance(outcome[1], Exception))
            saved = _scan_saved_return_from_frame(point, sys._getframe(1))
            flags["return_attempts"].append((point, kwargs.get("round"), kwargs.get("side"),
                                             kwargs.get("attempt", 1), interrupted, saved))
        if (point in {"run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup"}
                and not outcome[0] and isinstance(outcome[1], BaseException)
                and not isinstance(outcome[1], Exception)):
            flags["dependency_interrupts"].append((point, kwargs.get("round"), kwargs.get("side"),
                                                   kwargs.get("attempt", 1)))
        return outcome

    monkeypatch.setattr(ab_runner, "_call_dependency", count_dependency)
    original_findings = ab_diff.collect_side_findings

    def count_findings(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        round_number, side_label, _point, attempt = context or (kwargs.get("round"), kwargs.get("side"), "", 1)
        flags["dependency_calls"].append(("side.collect_findings", round_number, side_label, attempt))
        return original_findings(*args, **kwargs)

    monkeypatch.setattr(ab_diff, "collect_side_findings", count_findings)
    original_backfill = ab_runner._backfill_interrupts

    def count_report_attempt(state):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.report_backfill":
            flags["report_attempts"].add(context[3])
            flags["dependency_calls"].append(("run.report_attempt", None, None, context[3]))
        return original_backfill(state)

    monkeypatch.setattr(ab_runner, "_backfill_interrupts", count_report_attempt)
    original_final_result = ab_runner._final_result

    def count_result_reduce(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.result_reduce":
            flags["dependency_calls"].append(("run.result_reduce", None, None, context[3]))
        return original_final_result(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_final_result", count_result_reduce)
    original_reduce = ab_runner._reduce_events

    def count_fallback_reduce(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.result_reduce_fallback":
            flags["dependency_calls"].append(("run.result_reduce_fallback", None, None, context[3]))
        return original_reduce(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_reduce_events", count_fallback_reduce)
    original_fresh = dut_state.fresh_instance

    def fresh_instance(*args, **kwargs):
        instance = original_fresh(*args, **kwargs)
        flags["instances"].append(instance)
        return instance

    monkeypatch.setattr(dut_state, "fresh_instance", fresh_instance)
    original_cleanup = dut_state.cleanup_instance

    def cleanup_instance(instance, *args, **kwargs):
        flags["cleaned"].append(id(instance))
        # 外部 cleanup 的實際呼叫紀錄（第 20 輪）：上面的外部包裝只在呼叫者是 ab_runner 時記錄，而這個替身
        # 取代了模組屬性，呼叫者是它，所以 side.cleanup 從未進入依賴呼叫紀錄，上限表對它沒有約束力。
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "side.cleanup":
            flags["dependency_calls"].append(("side.cleanup", context[0], context[1], context[3]))
        return original_cleanup(instance, *args, **kwargs)

    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_instance)
    _scan_install_fail_flags(monkeypatch, flags, captured)
    original_write = jsonio.atomic_write_text
    original_replace = jsonio.os.replace
    flags["original_replace"] = original_replace

    def replace(source, target):
        result = original_replace(source, target)
        if Path(target) == flags["expected_output_path"] / "ab-report.json":
            context = ab_runner._EVENT_CONTEXT.get()
            attempt = context[3] if context is not None else None
            flags["successful_replacements"].append(attempt)
            flags["replace_succeeded"] = True
            hook = flags.get("replace_hook")
            if hook is not None:
                hook(source, target)
        return result

    monkeypatch.setattr(jsonio.os, "replace", replace)

    def write(target, content, *args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        report_attempt = (context[3] if context is not None
                          and context[2] == "run.report_atomic_write" else None)
        if report_attempt is not None:
            flags["dependency_calls"].append(("run.report_atomic_write", context[0], context[1], context[3]))
        try:
            result = original_write(target, content, *args, **kwargs)
        except BaseException:
            if report_attempt is not None:
                flags["report_attempt_results"][report_attempt] = False
            raise
        if report_attempt is not None:
            flags["report_attempt_results"][report_attempt] = True
        if Path(target).name == "ab-report.json":
            flags["renamed"] = True
        return result

    monkeypatch.setattr(jsonio, "atomic_write_text", write)

    original_dumps = jsonio.dumps_report

    def dumps(report, *args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.report_dumps":
            flags["dependency_calls"].append(("run.report_dumps", context[0], context[1], context[3]))
        return original_dumps(report, *args, **kwargs)

    monkeypatch.setattr(jsonio, "dumps_report", dumps)

    original_report_build = ab_runner._build_report

    def report_build(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.report_build":
            flags["dependency_calls"].append(("run.report_build", context[0], context[1], context[3]))
        return original_report_build(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_build_report", report_build)

    original_result_type = ab_runner.AbRunResult

    def result_projection(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.result_projection":
            flags["dependency_calls"].append(("run.result_projection", context[0], context[1], context[3]))
        return original_result_type(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "AbRunResult", result_projection)
    _scan_install_report_attempt_observer(monkeypatch, flags)
    calls = _capture_events_with_objects(monkeypatch)
    flags["dependency_capture_installed"] = True
    return env, flags, calls, captured


def _scan_violations(outcome, injected, flags, calls, captured, out_dir):
    """全域不變式（不寫逐格預期）。回傳違反的條目。

    1. 注入 K／S 時不得正常返回（更不會返回 PASS）。
    2. 重拋的是最早的原物件：情境本身沒有 K／S，必須是注入的那個物件（identity）。
    3. （2026-12-03 裁決）已核實的 FAIL 不得以非 FAIL 出現在報告或回傳值中；沒有報告時 run_ab 必須拋出例外。
    4. 同一來源沒有重複的 FAIL 事件：以內部來源鍵分組，finding＋finding_backfill 恰好一筆。
    5. 報告本名只會是完整的報告或不存在：存在時能完整 json.loads 且有 verdict。
    6. （OD-112 PASS 證據規則）以例外結束而磁碟上的報告是 PASS 時，注入必須在報告 rename 之後
       （已知限制二）；rename 之前到達的中斷不得留下 PASS 報告。
    7. （I9，第 12 輪補丁）fresh_instance 建立的每一個 instance，在 run_ab 結束時都已呼叫過 cleanup_instance。
    8. （I3）SECURED 後有報告，除非兩次報告嘗試都失敗。「失敗」以測試側獨立觀察為準：該次嘗試的任一階段
       （補記、組裝、序列化、投影、寫入）有例外逸出，或注入的例外落在該次嘗試內；只有 attempt 1、2 都記為
       失敗才適用例外。SECURED 的證明是 INSTRUCTION 事件觀察到證明敘述自己的儲存指令，加測試側實體檢查。
    9. 外部依賴呼叫不超過上限表；僅裁決列明的重試可放寬。
    10. 已保存的 cleanup／列冊違規不得因後續補做而從報告消失。
    """
    violations = []
    if "result" in outcome:
        violations.append("1:正常返回")
    if outcome.get("raised") is not injected:
        violations.append("2:重拋的不是注入物件")
    report = None
    path = out_dir / "ab-report.json"
    if path.exists():
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except Exception:  # noqa: BLE001 - 不完整即違反第 5 條
            violations.append("5:報告不完整")
            report = None
        else:
            if not _scan_report_completeness(report):
                violations.append("5:報告欄位、值域或型別不完整")
                report = None
    if flags.get("fail_at_injection"):
        if report is not None and report["verdict"] != "FAIL":
            violations.append("3:已核實 FAIL 在報告中不是 FAIL")
        if outcome.get("result") is not None and outcome["result"].verdict != "FAIL":
            violations.append("3:已核實 FAIL 在回傳值中不是 FAIL")
    if report is None and "raised" not in outcome:
        violations.append("3:沒有報告卻沒有拋出例外")
    if flags.get("secure_proof_expected_at_injection") and not flags.get("proof_observed_at_injection"):
        violations.append("A09:證據不足：安全條件敘述未觀察")
    if flags.get("secure_proof_expected_at_injection") and flags.get("proof_observed_at_injection") \
            and not flags.get("physical_output_verified_at_injection"):
        violations.append("A09:證據不足：實體輸出檢查未通過")
    cleaned = flags.get("cleaned", [])
    if any(id(instance) not in cleaned for instance in flags.get("instances", [])):
        violations.append("7:instance 沒有呼叫 cleanup")
    state_key = _scan_seam_value("local.state")
    state_expected = bool(flags.get("state_expected_at_injection"))
    captured_state = captured.get(state_key)
    journal = getattr(captured_state, _scan_seam_value("attribute.journal"), None) \
        if captured_state is not None else None
    event_rows = getattr(journal, "events", None) if journal is not None else None
    dependency_rows = flags.get("dependency_calls")
    if state_expected and (not flags.get("state_capture_installed") or captured_state is None
                           or journal is None or not isinstance(event_rows, list)
                           or not flags.get("dependency_capture_installed")
                           or not isinstance(dependency_rows, list)):
        violations.append("A18:證據不足：state、journal 或依賴呼叫紀錄缺失")
    events = event_rows if isinstance(event_rows, list) else []
    committed = _committed(calls, events)
    if any(count > 1 for count in _source_event_counts(calls, events).values()):
        violations.append("4:同一來源重複 FAIL 事件")
    if report is not None:
        for event, _exception, source_key in committed.values():
            if (source_key is not None and event.get("verdict") == "FAIL"
                    and event.get("kind") in {"finding", "finding_backfill"}
                    and not _scan_report_projection_matches(event, report["events"])):
                violations.append("4:已提交來源事件與報告事件不一致")
                break
    if report is not None and report["verdict"] == "PASS" and not flags.get("renamed_at_injection"):
        violations.append("6:rename 前的中斷留下 PASS 報告")
    attempts = flags.get("report_attempt_results")
    both_writes_failed = (isinstance(attempts, dict) and attempts.get(1) is False and attempts.get(2) is False)
    if ((flags.get("secured_at_injection") or flags.get("secured_observed"))
            and report is None and not both_writes_failed):
        violations.append("8:SECURED 後未嘗試報告")
    interrupted_redos = flags.get("redo_interrupted_before_entry", ())
    for point, round_number, side_label, attempt in flags.get("return_redos", ()):
        if point == "side.cleanup":
            # cleanup 的下限（第 20 輪）：要求的是「再進入外部一次」，不是某個包裝嘗試序號：進入前被打斷的嘗試
            # 不消耗外部呼叫，所以後面任何序號的嘗試事件都滿足；實際進入外部已達 2 次時不再要求。
            if _scan_cleanup_redo_missing(flags, events, (point, round_number, side_label, attempt)):
                violations.append(f"9:未補做 {point} attempt={attempt}")
            continue
        if not any(event.get("point") == point and event.get("round") == round_number
                   and event.get("side") == side_label and event.get("attempt") == attempt
                   and event.get("kind") in {"observation", "exception", "exception_backfill"}
                   for event in events):
            violations.extend(_scan_missing_redo_violations(
                (point, round_number, side_label, attempt), interrupted_redos, events, report))
    return_attempts = flags.get("return_attempts", ())
    for point, round_number, side_label, attempt, interrupted, saved in return_attempts:
        if point == "side.cleanup":
            if interrupted and not saved and _scan_cleanup_redo_missing(
                    flags, events, (point, round_number, side_label, attempt + 1), after=attempt):
                violations.append(f"9:未補做 {point} attempt={attempt + 1}")
            continue
        if not interrupted or saved or attempt >= 2:
            continue
        attempts = [row[3] for row in return_attempts
                    if row[:3] == (point, round_number, side_label)]
        if attempts.count(attempt + 1) != 1:
            violations.extend(_scan_missing_redo_violations(
                (point, round_number, side_label, attempt + 1), interrupted_redos, events, report))
    for saved in flags.get("saved_return_violations", ()):
        if report is None or not _scan_saved_violation_matches(saved, report):
            violations.append(f"10:已保存的 {saved['point']} 違規未保留")
    if report is not None:
        # 報告端以文字去重（_unique）：notes 不得有重複字串（R20-02）；不同來源的同類診斷文字帶各自的來源。
        report_notes = report.get("notes", [])
        duplicate = next((note for note in report_notes if isinstance(note, str) and report_notes.count(note) > 1),
                         None)
        if duplicate is not None:
            violations.append(f"10:報告 notes 重複：{duplicate[:40]}")
    over_limits = _dependency_limit_violations(flags)
    if over_limits:
        violations.extend(f"9:{point} 呼叫 {count} 次，上限 {limit} 次"
                          for point, count, limit, _basis in over_limits)
    return violations


_SCAN_CLEANUP_CALL_LIMIT = 2
_SCAN_CLEANUP_ATTEMPT_LIMIT = 3


def _scan_cleanup_redo_missing(flags, events, redo, *, after=None):
    """side.cleanup 的 I9 下限（第 20 輪）：嘗試被 K／S 打斷而沒有觀察到返回時，若實際進入外部的次數
    （依賴呼叫紀錄）< 2 且該次 attempt < 3，就必須有更後面的嘗試事件；沒有就是未補做。"""
    point, round_number, side_label, attempt = redo
    previous = attempt - 1 if after is None else after
    if previous >= _SCAN_CLEANUP_ATTEMPT_LIMIT:
        return False
    entered = sum(1 for call in flags.get("dependency_calls", ())
                  if tuple(call[:3]) == (point, round_number, side_label))
    if entered >= _SCAN_CLEANUP_CALL_LIMIT:
        return False
    return not any(event.get("point") == point and event.get("round") == round_number
                   and event.get("side") == side_label and isinstance(event.get("attempt"), int)
                   and event["attempt"] >= attempt
                   and event.get("kind") in {"observation", "exception", "exception_backfill"}
                   for event in events)


# R19-01（編排者裁定，依 s3.md 第 15 輪裁決第 3 項「補做也被中斷時，衍生結果照舊成立」）：雙注入時，第二個中斷落在
# 第一個中斷之後、補做的依賴進入之前，就是補做被中斷：不要求補做事件，改要求衍生結果成立。
_SCAN_REDO_DERIVED_POINTS = ("run.output_inventory", "run.finished_at", "run.finished_at_fallback")


def _scan_redo_derived_holds(point, events, report):
    """補做被中斷時的衍生結果：列冊有 run.output_inventory_incomplete；結束時間主來源降級到 fallback（有 fallback
    的事件）；fallback 退回開始時間（報告的 finished_at 等於 started_at）。"""
    if point == "run.output_inventory":
        return any(event.get("point") == "run.output_inventory_incomplete" and event.get("kind") == "derived"
                   for event in events)
    if point == "run.finished_at":
        return any(event.get("point") == "run.finished_at_fallback" for event in events)
    if point == "run.finished_at_fallback":
        return report is None or report.get("finished_at") == report.get("started_at")
    return False


def _scan_missing_redo_violations(redo, interrupted_redos, events, report):
    """沒有補做事件時的判定：補做在進入前被第二個中斷打斷（以實際事實判定）且屬於登錄的三個點者，改驗衍生結果；
    其餘一律是「未補做」。"""
    point, _round, _side, attempt = redo
    if redo in interrupted_redos and point in _SCAN_REDO_DERIVED_POINTS:
        if _scan_redo_derived_holds(point, events, report):
            return []
        return [f"9:補做被中斷但衍生結果缺失 {point} attempt={attempt}"]
    return [f"9:未補做 {point} attempt={attempt}"]


def _dependency_limit_violations(flags):
    counts = {}
    attempts_by_key = {}
    over = []
    for call in flags.get("dependency_calls", []):
        point, round_number, side_label, attempt = call[:4]
        rule = _DEPENDENCY_CALL_LIMITS.get(point)
        if rule is None:
            over.append((point, 1, 0, "未列入上限表"))
            continue
        invalid = []
        if round_number not in rule["rounds"]:
            invalid.append(f"round={round_number!r}")
        if side_label not in rule["sides"]:
            invalid.append(f"side={side_label!r}")
        if attempt not in rule["attempts"]:
            invalid.append(f"attempt={attempt!r}")
        if invalid:
            over.append((point, 1, rule["limit"], f"{rule['basis']}；範圍錯誤：{', '.join(invalid)}"))
            continue
        attempt_scope = attempt if rule["per_attempt"] else None
        argument_scope = call[4] if rule["per_argument"] and len(call) > 4 else None
        key = (point, round_number, side_label, attempt_scope, argument_scope)
        counts[key] = counts.get(key, 0) + 1
        attempts_by_key.setdefault(key, []).append(attempt)
    for key, count in counts.items():
        point = key[0]
        rule = _DEPENDENCY_CALL_LIMITS[point]
        limit = (flags.get("release_poll_limit", 1) if rule["limit"] == "release_poll_bound"
                 else rule["limit"])
        if rule["retry_on_interrupt"] and count > 1:
            # 第二次實際呼叫只補償「較早的實際呼叫被 K／S 打斷」：兩次呼叫的 attempt 相異，且較早那一次被中斷。
            attempts = attempts_by_key[key]
            retry_key = (point, key[1], key[2], min(attempts))
            # 較早那次嘗試被 K／S 打斷：打斷在外部呼叫內（依賴中斷），或落在該嘗試的事件 scope 內
            # （例如外部以一般例外失敗、入冊其例外時被打斷；產品沿用 HEAD 的行為，重做時再呼叫一次）。
            interrupted = (retry_key in flags.get("dependency_interrupts", ())
                           or retry_key in flags.get("scope_injections", ()))
            if not interrupted or len(set(attempts)) != len(attempts):
                limit = 1
        if count > limit:
            over.append((point, count, limit, rule["basis"]))
    return over


def _scan_record(tmp_path, monkeypatch, scenario, *, accept=None):
    with monkeypatch.context() as patch:
        env, _flags, _calls, _captured = _scan_prepare(tmp_path, patch, scenario)
        scan = _LineScan(accept=accept, output_dir=tmp_path / "out")
        expected_exit = {
            **dict.fromkeys(_SCAN_SCENARIOS, "return"),
            **dict.fromkeys(_HSCAN_SCENARIOS, "return"),
            "unsafe-out-dir": HarnessError,
            "r17-secured-lstat-fails": HarnessError,
        }.get(scenario)
        if expected_exit is None:
            raise AssertionError(f"記錄情境未宣告預期出口：{scenario}")
        scan.record_complete = False
        try:
            scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 非預期出口（含測試自身錯誤）直接使記錄失敗
            if expected_exit == "return" or not isinstance(expected_exit, type) or not isinstance(exc, expected_exit):
                raise
            scan.record_exit = "raise"
        else:
            if expected_exit != "return":
                raise AssertionError(f"記錄情境 {scenario} 預期拋出 {expected_exit.__name__}，卻正常返回")
            scan.record_exit = "return"
        heartbeat = _scan_heartbeat_violations(scan)
        if heartbeat:
            raise AssertionError("證據不足：監測失效（記錄階段心跳未收到）")
        scan.record_complete = True
        if not scan.record_complete:
            raise AssertionError(f"記錄情境 {scenario} 未完成")
        if not scan.secure_output_returned:
            # A09（第 18 輪，已知限制五／A09）：證明敘述被執行不等於產品宣稱 SECURED。記錄階段是完整、無注入的一次執行，
            # secure_output 的 RETURN 指令沒有被觀察到，代表這條路徑的結果是拒絕（例如 unsafe-out-dir：條件算出
            # False、目錄被移除、重拋第一個中斷），之後的鍵都不要求「已看到證明」與實體檢查。
            # 依據是獨立的返回指令觀察，不讀產品的 output_secured；這個放寬只讓「不要求證明」成立，
            # SECURED 仍只由 _scan_secured_at_injection（證明加實體檢查）判定。
            scan.proof_at_key = dict.fromkeys(scan.proof_at_key, False)
    return scan


def _scan_capture_injection_facts(flags, scan, captured):
    """每次注入都更新已核實事實；只累積，不保存第一次的舊旗標。"""
    scan.created_output_identity = flags.get("created_output_identity")
    flags["fail_at_injection"] = flags.get("fail_at_injection", False) or bool(flags["verified_fail"])
    # I6 的豁免事實以第一次注入（被重拋的中斷）的取樣為準，後續注入不得以 OR 累積（R18-06）。
    if not flags.get("renamed_first_sampled"):
        flags["renamed_at_injection"] = bool(flags.get("replace_succeeded"))
        flags["renamed_first_sampled"] = True
    secured_at_injection = _scan_secured_at_injection(scan)
    flags["secured_at_injection"] = flags.get("secured_at_injection", False) or secured_at_injection
    flags.setdefault("security_samples", []).append({
        "proof_at_injection": scan.proof_statement_observed or scan.secure_output_returned,
        "proof_event_count": getattr(scan, "proof_observation_count", 0),
        "physical_verified": scan.physical_output_verified,
    })
    flags["secure_proof_expected_at_injection"] = flags.get("secure_proof_expected_at_injection", False) \
        or scan.proof_expected_at_injection
    flags["proof_observed_at_injection"] = flags.get("proof_observed_at_injection", False) \
        or scan.proof_statement_observed or scan.secure_output_returned
    flags["physical_output_verified_at_injection"] = flags.get("physical_output_verified_at_injection", False) \
        or scan.physical_output_verified
    flags["state_expected_at_injection"] = flags.get("state_expected_at_injection", False) or (
        _scan_state_exists_at_injection(scan)
    )
    for saved_violation in _scan_saved_return_violations(scan, captured):
        if saved_violation not in flags["saved_return_violations"]:
            flags["saved_return_violations"].append(saved_violation)
    # 第二次（含）以後的注入：先前已要求的補做若這時還沒有進入依賴（依賴呼叫紀錄沒有該 attempt），
    # 這次注入就打在補做進入之前，補做被中斷（事實：注入次數與依賴呼叫紀錄，不看位置）。
    flags["injection_count"] = flags.get("injection_count", 0) + 1
    if flags["injection_count"] > 1:
        called = {tuple(call[:4]) for call in flags.get("dependency_calls", ())}
        for pending in flags["return_redos"]:
            # 補做被中斷必須是補做已經開始：嘗試計數已到達補做的 attempt（R20-03）；計數還沒到達，
            # 產品之後照第 15 輪第 1 項仍會補做，不得放寬（否則「不補做」的產品變異會漏網）。
            if pending not in called and pending not in flags.setdefault("redo_interrupted_before_entry", []) \
                    and _scan_attempts_reached(pending[0], pending[3], scan.injection_frame):
                flags["redo_interrupted_before_entry"].append(pending)
    redo = _scan_return_redo_requirement(scan)
    if redo is not None and redo not in flags["return_redos"]:
        flags["return_redos"].append(redo)
    scope = ab_runner._EVENT_CONTEXT.get()
    if scope is not None and scope[2] == "side.cleanup":
        flags.setdefault("scope_injections", []).append(("side.cleanup", scope[0], scope[1], scope[3]))
    # 注入的例外本身就是這次報告嘗試的逸出例外：事件 scope 內以 scope 的 attempt 為準，scope 之間的行
    # （例如 report_kwargs 組裝、_emit_observation）以測試側從堆疊讀到的嘗試序號為準。
    context = ab_runner._EVENT_CONTEXT.get()
    injected_attempt = _scan_injected_report_attempt(scan)
    if context is not None and context[2] in _REPORT_ATTEMPT_SCOPES:
        injected_attempt = context[3]
    if injected_attempt is not None:
        flags["report_attempts"].add(injected_attempt)
        flags["report_attempt_results"].setdefault(injected_attempt, False)


def _scan_injected_report_attempt(scan):
    """注入點在共同出口的報告迴圈內時，回傳目前是第幾次報告嘗試；否則 None（來源是堆疊，不是產品旗標）。"""
    frame = scan.injection_frame
    exit_name = _scan_seam_value("qualname.common_exit")
    while frame is not None:
        if frame.f_code.co_qualname == exit_name:
            value = frame.f_locals.get(_scan_seam_value("local.report_attempt"))
            return value if isinstance(value, int) and not isinstance(value, bool) and value >= 1 else None
        frame = frame.f_back
    return None


def _scan_state_exists_at_injection(scan):
    frame = scan.injection_frame
    while frame is not None:
        if frame.f_code.co_qualname == _scan_seam_value("qualname.run_ab"):
            state_name = _scan_seam_value("local.state")
            return state_name in frame.f_locals and frame.f_locals[state_name] is not None
        frame = frame.f_back
    return False


def _scan_inject(tmp_path, monkeypatch, scenario, key, exception, *, before_judge=None, before_run=None, accept=None,
                 record=None, facts_out=None):
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path, patch, scenario)
        scan = _LineScan(key, exception, accept=accept, output_dir=tmp_path / "out",
                         expected_proof=getattr(record, "proof_at_key", None))

        def on_inject():
            _scan_capture_injection_facts(flags, scan, captured)

        scan.on_inject = on_inject
        if before_run is not None:
            before_run(flags, scan, captured)
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 掃描要檢查出口物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        flags["monitor_heartbeat_ok"] = scan.monitor_heartbeat_ok
        flags["created_output_identity"] = scan.created_output_identity = flags.get("created_output_identity")
        flags["output_dir"] = scan.output_dir
        _scan_finalize_security_samples(flags, scan)
        flags["secured_observed"] = flags.get("secured_observed", flags.get("secured_at_injection", False))
        heartbeat = _scan_heartbeat_violations(scan)
        if heartbeat:
            return heartbeat
        if not scan.injected:
            return ["0:未注入（執行路徑與記錄不同）"]
        if before_judge is not None:
            before_judge(flags, outcome, tmp_path / "out")
        if facts_out is not None:
            facts_out.update(flags)
        return _scan_violations(outcome, exception, flags, calls, captured, tmp_path / "out")


def _scan_remove_leaked_run_dirs(instances):
    """測試衛生：掃描每格結束後移除本格建立、仍存在的 /tmp/sw-ab-* run 目錄（例如情境本身讓 cleanup 失敗），
    不影響不變式的判斷；I9 本身由不變式 7 檢查。"""
    for instance in instances:
        run_dir = instance.env.get("SERIALWRAP_RUN_DIR") if hasattr(instance, "env") else None
        if run_dir and Path(run_dir).name.startswith("sw-ab-") and Path(run_dir).parent == Path("/tmp"):
            shutil.rmtree(run_dir, ignore_errors=True)


# 排除清單：只列違反不變式、且屬於已知限制一～三的行；以內容定位（函式、去掉前後空白的原文、同一函式內
# 第幾次出現），不用行號。(檔名, 函式, 原文, 第幾次, 已知限制, 理由)
_SCAN_EXCLUSIONS = (
    # 目前為空：第 12 輪全量掃描沒有落在已知限制一～三而違反不變式的行。
)
_KNOWN_LIMITS = {"已知限制一", "已知限制二", "已知限制三"}

# A-22：每列排除都要綁定（不變式代碼, 可驗證的事件前提）；只濾掉符合的那一條違反，同格其他違反照樣 FAIL。
# 鍵為排除列的內容定位 (函式, 原文, 第幾次)。目前 _SCAN_EXCLUSIONS 為空，所以綁定表也為空。
_SCAN_EXCLUSION_BINDINGS = {}
# 各已知限制可排除的不變式代碼（擁有者 2026-12-06 核准的 A-22 收緊版）：已知限制一不開放用表豁免，將來逐案由
# 編排者裁決；已知限制二只可排除不變式 3、6；已知限制三只可排除不變式 5。
_SCAN_LIMIT_INVARIANTS = {
    "已知限制一": set(),
    "已知限制二": {"3", "6"},
    "已知限制三": {"5"},
}
# 前提與限制的綁定（同一份核准）：排除列的事件前提必須屬於該列已知限制可用的前提，「限制與前提不相配」
# 就是格式問題；已知限制一沒有可用的前提。
_SCAN_LIMIT_PREMISES = {
    "已知限制一": set(),
    "已知限制二": {"report_renamed_before_injection"},
    "已知限制三": {"tmp_residue_present"},
}


def _scan_tmp_residue(facts):
    output_dir = facts.get("output_dir")
    return output_dir is not None and any(Path(output_dir).glob("ab-report.json.*.tmp"))


# 可驗證的事件前提：以注入當下收集的事實（facts）判斷，不憑位置。
_SCAN_PREMISES = {
    "report_renamed_before_injection": lambda facts: bool(facts.get("renamed_at_injection")),
    "tmp_residue_present": _scan_tmp_residue,
}


def _scan_filter_bound(found, binding, facts, premises=None):
    """依綁定 (不變式代碼, 前提名稱) 從 found 濾出被排除的違反；前提不成立或沒有綁定就一條都不排除。"""
    if binding is None:
        return list(found), []
    code, premise = binding
    check = (_SCAN_PREMISES if premises is None else premises).get(premise)
    holds = check is not None and bool(check(facts))
    remaining, excluded = [], []
    for item in found:
        if holds and item.split(":", 1)[0] == code:
            excluded.append(item)
        else:
            remaining.append(item)
    return remaining, excluded


def _scan_split_excluded(qualname, lineno, span, found, facts, *, exclusions=None, bindings=None, premises=None):
    locator = _line_locator(qualname, lineno, span)
    rows = _SCAN_EXCLUSIONS if exclusions is None else exclusions
    if not any(entry[1:4] == locator for entry in rows):
        return list(found), []
    table = _SCAN_EXCLUSION_BINDINGS if bindings is None else bindings
    return _scan_filter_bound(found, table.get(locator), facts, premises)


def _scan_exclusion_format_problems(entries, bindings, limit_invariants, premises, limit_premises):
    """A-22/A-27：排除列的格式核對：每列都有綁定；不變式屬該已知限制可排除者；前提已登錄且與該限制相配；
    理由非空；無孤兒綁定。"""
    problems = []
    locators = set()
    for entry in entries:
        locator = tuple(entry[1:4])
        locators.add(locator)
        limit, reason = entry[4], entry[5]
        binding = bindings.get(locator)
        if not str(reason).strip():
            problems.append(f"{locator} 沒有理由")
        if binding is None:
            problems.append(f"{locator} 沒有綁定不變式與事件前提")
            continue
        code, premise = binding
        if code not in limit_invariants.get(limit, set()):
            problems.append(f"{locator} 的不變式 {code} 不屬於 {limit} 可排除的範圍")
        if premise not in premises:
            problems.append(f"{locator} 的事件前提 {premise} 未登錄")
        elif premise not in limit_premises.get(limit, set()):
            problems.append(f"{locator} 的事件前提 {premise} 與 {limit} 不相配")
    problems.extend(f"{locator} 的綁定沒有對應的排除列" for locator in bindings if locator not in locators)
    return problems

def _scan_excluded(qualname, lineno, span):
    locator = _line_locator(qualname, lineno, span)
    return any(entry[1:4] == locator for entry in _SCAN_EXCLUSIONS)


def _scan_cells(scan, *, sample=None, seed="1203"):
    keys = list(scan.keys)
    if sample is not None and sample < len(keys):
        keys = random.Random(seed).sample(keys, sample)
    return keys


def _scan_run_cells(tmp_path, monkeypatch, scenario, keys, exception_factory, scan):
    """逐鍵注入；回傳未被排除的違反與被排除（已知限制或待裁決）的違反。"""
    violations, excluded = [], []
    injected_count = 0
    for index, key in enumerate(keys):
        cell = tmp_path / f"c{index}"
        cell.mkdir(parents=True)
        facts = {}
        found = _scan_inject(cell, monkeypatch, scenario, key, exception_factory(), record=scan, facts_out=facts)
        shutil.rmtree(cell, ignore_errors=True)
        if not any(item.startswith("0:") for item in found):
            injected_count += 1
        if not found:
            continue
        qualname, lineno, scope = key
        # A-22：只濾掉綁定的那一條違反；同格其他違反照樣回報。
        remaining, dropped = _scan_split_excluded(qualname, lineno, scan.spans[qualname], found, facts)
        if dropped:
            excluded.append((qualname, lineno, scope, _line_text(lineno), dropped))
        if remaining:
            violations.append((qualname, lineno, scope, _line_text(lineno), remaining))
    return violations, excluded, injected_count


def _scan_full_scan_evidence(k_keys, s_keys, k_injected, s_injected):
    """全量分母必須有 K、S 鍵，且實際注入數與兩個分母相符。"""
    if not k_keys or not s_keys:
        return ["A29:證據不足：全量 K／S 鍵集必須非空"]
    if k_injected != len(k_keys) or s_injected != len(s_keys):
        return [f"A29:證據不足：全量注入格數不符 K={k_injected}/{len(k_keys)} S={s_injected}/{len(s_keys)}"]
    return []


# 固定子集：每個情境以固定種子抽 K 14 格、S 2 格（整檔增加約 30 秒內）。全量另有一格，見下方。
_SCAN_FIXED_K = 14
_SCAN_FIXED_S = 2


@_settrace_only
@pytest.mark.parametrize("scenario", list(_SCAN_SCENARIOS))
def test_r12_scan_whole_path_fixed_subset(tmp_path, monkeypatch, scenario):
    """整條執行路徑的逐行注入掃描（固定子集；2026-12-03 第 12 輪追加，OD-112）。

    只掃 tools/stage3/ab_runner.py 自己的行；依賴（suites、ab_diff、ab_verdict、jsonio、dut_state 等）的
    內部行不掃：K 落在依賴內部，等同依賴邊界收到 K，已由依賴邊界格涵蓋。每個情境先跑一次記錄執行路徑，
    以「(函式, 行號, 事件 scope)」為鍵取每個鍵的第一次出現，在該行之前注入一次 K（或 S）。all-pass 情境以
    SECURED 階段切換格取代一個隨機 K 格；報告首寫失敗情境以第 2 次補記格取代一個隨機 K 格，覆蓋不變式 8
    的兩種邊界。每次注入只檢查 _scan_violations 的全域不變式，不寫逐格預期。違反者必須落在
    _SCAN_EXCLUSIONS（已知限制一～三）。
    """
    scan = _scan_record(tmp_path / "record", monkeypatch, scenario)
    assert scan.keys
    k_keys = _scan_cells(scan, sample=_SCAN_FIXED_K, seed=f"{scenario}-k-1203")
    if scenario == "all-pass":
        secured_transition = [key for key in scan.keys
                             if key[0] == "run_ab" and _line_text(key[1]) == 'phase = "main"']
        assert len(secured_transition) == 1, secured_transition
        k_keys[-1] = secured_transition[0]
    elif scenario == "report-first-write-fails":
        second_backfill = [key for key in scan.keys
                           if key[0] == "run_ab.<locals>.common_exit"
                           and _line_text(key[1]) == "_backfill_interrupts(state)"
                           and key[2] == (None, None, "run.report_backfill", 2)]
        assert len(second_backfill) == 1, second_backfill
        k_keys[-1] = second_backfill[0]
    s_keys = _scan_cells(scan, sample=_SCAN_FIXED_S, seed=f"{scenario}-s-1203")
    violations, _excluded, _k_injected = _scan_run_cells(tmp_path / "k", monkeypatch, scenario, k_keys,
                                                          lambda: KeyboardInterrupt("scan K"), scan)
    s_violations, _s_excluded, _s_injected = _scan_run_cells(tmp_path / "s", monkeypatch, scenario, s_keys,
                                                              lambda: SystemExit(7), scan)
    assert violations + s_violations == []


_SCAN_FULL_ENV = "SERIALWRAP_AB_FULL_SCAN"


@_settrace_only
@pytest.mark.skipif(os.environ.get(_SCAN_FULL_ENV) != "1",
                    reason=f"全量掃描需設定 {_SCAN_FULL_ENV}=1")
@pytest.mark.parametrize("scenario", list(_SCAN_SCENARIOS))
def test_r12_scan_whole_path_full(tmp_path, monkeypatch, scenario):
    """整條執行路徑的逐行注入掃描（全量）：每個鍵注入 K；S 以固定種子抽 1/5 的鍵。規則同固定子集。

    全量需時數十分鐘，預設不跑（環境變數開啟）；結果（各情境的格數、耗時、違反）由執行者另行記錄。
    """
    scan = _scan_record(tmp_path / "record", monkeypatch, scenario)
    keys = _scan_cells(scan)
    s_keys = _scan_cells(scan, sample=max(1, len(keys) // 5), seed=f"{scenario}-full-s-1203")
    started = time.perf_counter()
    violations, excluded, k_injected = _scan_run_cells(tmp_path / "k", monkeypatch, scenario, keys,
                                                       lambda: KeyboardInterrupt("scan K"), scan)
    s_violations, s_excluded, s_injected = _scan_run_cells(tmp_path / "s", monkeypatch, scenario, s_keys,
                                                            lambda: SystemExit(7), scan)
    elapsed = time.perf_counter() - started
    summary = {"scenario": scenario, "k_cells": len(keys), "s_cells": len(s_keys), "seconds": round(elapsed, 1),
               "excluded": len(excluded) + len(s_excluded),
               "violations": [(q, l, s, t, f) for q, l, s, t, f in violations + s_violations]}
    out = os.environ.get("SERIALWRAP_AB_FULL_SCAN_OUT")
    if out:
        with open(out, "a", encoding="utf-8") as handle:
            handle.write(json.dumps(summary, ensure_ascii=False) + "\n")
    assert _scan_full_scan_evidence(keys, s_keys, k_injected, s_injected) == []
    assert violations + s_violations == [], summary
    assert violations + s_violations == []


def test_r12_scan_exclusions_are_registered_and_current():
    """排除清單的守門：每一列都屬已知限制一～三且有理由、不重複，並且仍對應到 ab_runner.py 中真實存在的行
    （以函式名、去掉前後空白的原文與第幾次出現定位；過期的列會變紅）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    spans = {}

    def collect(node, prefix):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = f"{prefix}{child.name}"
                spans[name] = (child.lineno, child.end_lineno)
                collect(child, f"{name}.<locals>.")
            elif isinstance(child, ast.ClassDef):
                collect(child, f"{prefix}{child.name}.")
            else:
                collect(child, prefix)

    collect(tree, "")
    lines = source.splitlines()
    assert len({entry[1:4] for entry in _SCAN_EXCLUSIONS}) == len(_SCAN_EXCLUSIONS)
    for filename, qualname, text, occurrence, limit, reason in _SCAN_EXCLUSIONS:
        assert filename == "tools/stage3/ab_runner.py"
        assert limit in _KNOWN_LIMITS and reason.strip(), (qualname, text)
        assert qualname in spans, qualname
        first, last = spans[qualname]
        matches = [number for number in range(first, last + 1) if lines[number - 1].strip() == text]
        assert len(matches) >= occurrence, (qualname, text, occurrence)


# ---- 指定函式的逐行注入（R12-01、R12-03、R12-04 的目標窗口） -----------------------------------------------


def _sweep_lines(tmp_path, monkeypatch, install, *, accept, active=None, exception_factory, check):
    """記錄 install 建立的情境中、accept(ctx, frame) 成立的 frame 實際執行的行（第一次出現；鍵不含 scope），
    再逐行注入一次例外並以 check(ctx, injected, outcome, out_dir) 檢查。回傳 [(鍵, 原文, 問題)]。"""
    def make_scan(ctx, target=None, exception=None):
        return _LineScan(target, exception, with_scope=False, accept=lambda frame: accept(ctx, frame),
                         active=(lambda: active(ctx)) if active is not None else None)

    record_dir = tmp_path / "record"
    record_dir.mkdir()
    with monkeypatch.context() as patch:
        ctx = install(record_dir, patch)
        recorder = make_scan(ctx)
        try:
            recorder.run(lambda: _run(record_dir, ctx["env"], **ctx.get("run_kwargs", {})))
        except BaseException:  # noqa: BLE001 - 記錄執行路徑
            pass
    assert recorder.keys
    results = []
    for index, key in enumerate(recorder.keys):
        cell = tmp_path / f"c{index}"
        cell.mkdir()
        with monkeypatch.context() as patch:
            ctx = install(cell, patch)
            injected = exception_factory()
            scan = make_scan(ctx, key, injected)
            scan.on_inject = lambda: ctx.get("on_inject", lambda: None)()
            outcome = {}
            try:
                outcome["result"] = scan.run(lambda: _run(cell, ctx["env"], **ctx.get("run_kwargs", {})))
            except BaseException as exc:  # noqa: BLE001 - 檢查出口物件
                outcome["raised"] = exc
            problems = ["未注入"] if not scan.injected else check(ctx, injected, outcome, cell / "out")
        shutil.rmtree(cell, ignore_errors=True)
        results.append((key, _line_text(key[1]), problems))
    return results


def _r12_01_common_checks(ctx, outcome, earliest, expected):
    """R12-01 每格的斷言：重拋最早的原物件；原始中斷清單中每個原物件恰一筆事件；每個來源恰一筆 FAIL 事件與
    一筆來源列；已成立的 FAIL 保持 FAIL、reason 依 I5b；最終不是 PASS。"""
    problems = []
    if outcome.get("raised") is not earliest:
        problems.append("重拋的不是最早的原物件")
    state = ctx["captured"]["state"]
    events = state.journal.events
    originals = [item[0] for item in state.journal.interrupts]
    counts = _object_event_counts(ctx["calls"], events, originals)
    if any(count != 1 for count in counts):
        problems.append(f"原物件事件數 {counts}")
    sources = _source_event_counts(ctx["calls"], events)
    rows = len(state.product_failures) + len(state.safety_findings)
    if any(count != 1 for count in sources.values()) or len(sources) != rows or rows < 1:
        problems.append(f"來源事件 {sorted(sources.values())}／來源列 {rows}")
    report_path = ctx["out"] / "ab-report.json"
    report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.is_file() else None
    if report is None or (report["verdict"], report["reason_code"]) != expected:
        problems.append(f"判定 {None if report is None else (report['verdict'], report['reason_code'])}")
    return problems


@_settrace_only
def test_r12_01_s_recording_interrupted_by_k_at_every_line(tmp_path, monkeypatch):
    """R12-01（terra 情境一）：B 已有產品 FAIL、side.release_result 收到 S，S 的入冊在 _emit_exception、
    _EventJournal.emit 與 _SideProgress.abort（入冊之後的 abort 碼與 note）的每一行之前被 K 打斷（K 只在處理 S
    的 frame 內注入）。

    每格斷言：重拋 S（最早的原物件）；原始中斷清單中每個原物件在 journal 恰一筆事件（正常或補記）；來源恰一筆
    FAIL 事件與一筆來源列；FAIL 保持 FAIL，reason 依 I5b 為第一個 S 的 HARNESS_SUITE_INFRA_ERROR；不是 PASS。
    這兩個函式沒有 except，沒有屬已知限制一而跳過的行。
    """
    def install(root, patch):
        env = _env(root, b_product_fail_rounds=(1,))
        s_exc = SystemExit(9)
        _inject_t6_fault(patch, "observation", "side.release_result", s_exc, round_number=1, side_label="B")
        calls = _capture_events_with_objects(patch)
        return {"env": env, "s": s_exc, "calls": calls, "captured": _capture_run_state(patch), "out": root / "out"}

    def accept(ctx, frame):
        name = frame.f_code.co_qualname
        if name == "_EventJournal.emit":
            return frame.f_locals.get("exception") is ctx["s"]
        if name == "_SideProgress.abort":
            caller = frame.f_back
            return caller is not None and caller.f_locals.get("exc") is ctx["s"]
        return name == "_emit_exception" and frame.f_locals.get("exc") is ctx["s"]

    results = _sweep_lines(
        tmp_path, monkeypatch, install, accept=accept,
        exception_factory=lambda: KeyboardInterrupt("K during S recording"),
        check=lambda ctx, _k, outcome, _out: _r12_01_common_checks(
            ctx, outcome, ctx["s"], ("FAIL", "HARNESS_SUITE_INFRA_ERROR")),
    )
    assert len(results) >= 10
    assert [(key[0], text, problems) for key, text, problems in results if problems] == []


_R12_01_SOURCE_SCENARIOS = ("side-product", "diff-safety")


@_settrace_only
@pytest.mark.parametrize("scenario", _R12_01_SOURCE_SCENARIOS)
def test_r12_01_source_registration_interrupted_by_k_at_every_line(tmp_path, monkeypatch, scenario):
    """R12-01（terra 情境二）：_r11_01_env 的來源 FAIL 入冊時，在 _EventJournal.emit（帶來源鍵的那次）與
    _register_product_failure／_register_safety_finding 的每一行之前注入 K。

    涵蓋單側路徑＋產品 helper（side-product）與比較區補登路徑＋safety helper（diff-safety）。side-safety、
    a-cross、t7-b 與其共用同一組 helper 與補登路徑，為把這組掃描控制在 30 秒內（每格約 0.25 秒）只列在
    R11-01 的既有格；T7 列另有 R12-04 的逐行掃描。每格斷言同情境一，重拋 K、判定 FAIL／HARNESS_ABORTED。
    這些函式沒有 except，沒有跳過的行。
    """
    point, side, _catcher = _R11_01_POINTS[scenario]
    helper = "_register_safety_finding" if scenario == "diff-safety" else "_register_product_failure"

    def install(root, patch):
        env = _r11_01_env(root, patch, scenario)
        calls = _capture_events_with_objects(patch)
        return {"env": env, "calls": calls, "captured": _capture_run_state(patch), "out": root / "out"}

    def accept(_ctx, frame):
        name = frame.f_code.co_qualname
        if name == "_EventJournal.emit":
            return frame.f_locals.get("source_key") is not None
        return name == helper

    def check(ctx, injected, outcome, _out):
        return _r12_01_common_checks(ctx, outcome, injected, ("FAIL", "HARNESS_ABORTED"))

    results = _sweep_lines(tmp_path, monkeypatch, install, accept=accept,
                           exception_factory=lambda: KeyboardInterrupt("K during source registration"),
                           check=check)
    assert len(results) >= 10
    assert [(key[0], text, problems) for key, text, problems in results if problems] == []


@_settrace_only
def test_r12_03_presecured_late_interrupt_never_replaces_first_original(tmp_path, monkeypatch):
    """R12-03：預安全階段 chmod 拋 K（安全條件仍成立），之後在預安全階段的每一個可執行行（到主流程的
    out_dir.chmod 入冊為止，含被呼叫的 ab_runner 函式）注入 S。

    每格斷言：重拋第一個 K；沒有回傳值；若有報告，不是 PASS。跳過的行：S 到達時第一個 K 還沒進原始中斷清單
    （chmod 的 except 子句、其第一個敘述 _record_interrupt 與記帳原語中 append 之前的行），屬已知限制一；
    這些行逐一列在 skipped，並斷言跳過的行全部位於 K 登記完成之前。
    """
    def install(root, patch):
        env = _env(root)
        output = root / "out"
        patch.setattr(ab_runner, "os", _posix_os_proxy())
        _patch_out_dir_stat(patch, output, mode=0o700)
        k_exc = KeyboardInterrupt("chmod K")
        ctx = {"env": env, "k": k_exc, "out": output, "started": False, "ended": False,
               "captured": _capture_run_state(patch)}

        def fail_chmod(path, *_args, **_kwargs):
            if Path(path) == output:
                ctx["started"] = True
                raise k_exc

        patch.setattr(Path, "chmod", fail_chmod)
        original_emit_exception = ab_runner._emit_exception

        def emit_exception(state, point, *args, **kwargs):
            if point == "out_dir.chmod":
                ctx["ended"] = True
            return original_emit_exception(state, point, *args, **kwargs)

        patch.setattr(ab_runner, "_emit_exception", emit_exception)

        def on_inject():
            interrupts = ctx["captured"]["state"].journal.interrupts or []
            ctx["k_recorded"] = any(item[0] is k_exc for item in interrupts)

        ctx["on_inject"] = on_inject
        return ctx

    def check(ctx, _s, outcome, out_dir):
        if not ctx.get("k_recorded"):
            return ["skip:已知限制一"]
        problems = []
        if outcome.get("raised") is not ctx["k"]:
            problems.append(f"重拋 {type(outcome.get('raised')).__name__}")
        if "result" in outcome:
            problems.append("正常返回")
        report_path = out_dir / "ab-report.json"
        if report_path.is_file() and json.loads(report_path.read_text(encoding="utf-8"))["verdict"] == "PASS":
            problems.append("PASS 報告")
        return problems

    results = _sweep_lines(tmp_path, monkeypatch, install,
                           accept=lambda _ctx, _frame: True,
                           active=lambda ctx: ctx["started"] and not ctx["ended"],
                           exception_factory=lambda: SystemExit(5), check=check)
    skipped = [(key[0], text) for key, text, problems in results if problems == ["skip:已知限制一"]]
    failures = [(key[0], text, problems) for key, text, problems in results
                if problems and problems != ["skip:已知限制一"]]
    assert len(results) - len(skipped) >= 5
    assert {name for name, _text in skipped} <= {"run_ab", "run_ab.<locals>.secure_output", "_record_interrupt",
                                                 "_EventJournal.record_interrupt"}
    assert failures == []


def _r12_04_dependency_sweep(tmp_path, monkeypatch, *, scenario, qualname, accept_frame, dependency, check_kept,
                             match=lambda _args, _kwargs: True):
    """R12-04：在 qualname 函式（accept_frame 成立的 frame）的每一行注入 K。依賴（module, name）中 match 成立的
    那次呼叫已返回者，其 FAIL 來源或所有權必須保住；尚未返回者不屬此保證，列為 not-returned。"""
    module, name = dependency

    def install(root, patch):
        env = _r11_01_env(root, patch, scenario) if scenario != "plain-b-fail" else _env(
            root, b_product_fail_rounds=(1,))
        ctx = {"env": env, "out": root / "out", "returned": 0, "calls": 0,
               "captured": _capture_run_state(patch)}
        original = getattr(module, name)

        def wrapped(*args, **kwargs):
            counted = match(args, kwargs)
            ctx["calls"] += counted
            value = original(*args, **kwargs)
            ctx["returned"] += counted
            return value

        patch.setattr(module, name, wrapped)
        created, _released, cleaned = _install_cleanup_spies(patch)
        ctx["created"], ctx["cleaned"] = created, cleaned

        def on_inject():
            ctx["returned_at_injection"] = ctx["returned"]

        ctx["on_inject"] = on_inject
        return ctx

    def check(ctx, injected, outcome, out_dir):
        problems = []
        if outcome.get("raised") is not injected:
            problems.append("重拋的不是 K")
        if not ctx.get("returned_at_injection"):
            return problems + ["not-returned"]
        problems += check_kept(ctx, out_dir)
        return problems

    results = _sweep_lines(tmp_path, monkeypatch, install,
                           accept=lambda _ctx, frame: frame.f_code.co_qualname == qualname and accept_frame(frame),
                           exception_factory=lambda: KeyboardInterrupt("K after dependency"), check=check)
    returned = [item for item in results if "not-returned" not in item[2]]
    failures = [(key[0], text, problems) for key, text, problems in returned if problems]
    not_returned = [(key[0], text) for key, text, problems in results if "not-returned" in problems]
    return returned, failures, not_returned


def _kept_fail(ctx, out_dir):
    report_path = out_dir / "ab-report.json"
    report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.is_file() else None
    problems = []
    if report is None or report["verdict"] != "FAIL":
        problems.append(f"已回傳的 FAIL 遺失（{None if report is None else report['verdict']}）")
    if ctx["calls"] != 1:
        problems.append(f"外部呼叫 {ctx['calls']} 次")
    return problems


@_settrace_only
def test_r12_04_diff_returned_safety_fail_survives_k_at_every_call_dependency_line(tmp_path, monkeypatch):
    """R12-04：diff-safety 情境，在 _call_dependency（point == "round.diff_l15"）與 _compare_round 內保存 diff
    的包裝函式的每一行注入 K。diff_l15 已返回者：已回傳的 safety FAIL 保住、最終 FAIL、外部呼叫恰一次、重拋 K。
    diff_l15 尚未返回時注入的行（function(...) 本身之前）沒有回傳值，FAIL 本來就不存在，不屬此保證，
    逐一列在 not_returned 並斷言重拋 K。"""
    returned, failures, not_returned = _r12_04_dependency_sweep(
        tmp_path, monkeypatch, scenario="diff-safety", qualname="_call_dependency",
        accept_frame=lambda frame: frame.f_locals.get("point") == "round.diff_l15",
        dependency=(ab_diff, "diff_l15"), check_kept=_kept_fail)
    assert returned and not_returned
    assert failures == []


@_settrace_only
def test_r12_04_side_findings_returned_fail_survives_k_at_every_collect_line(tmp_path, monkeypatch):
    """R12-04 同類稽核（collect_side_findings）：B 的單側收集在 _collect_findings 的每一行注入 K；依賴已返回者，
    B 的已核實產品 FAIL 必須保住、外部呼叫恰一次。"""
    returned, failures, not_returned = _r12_04_dependency_sweep(
        tmp_path, monkeypatch, scenario="plain-b-fail", qualname="_collect_findings",
        accept_frame=lambda frame: getattr(frame.f_locals.get("progress"), "label", None) == "B",
        dependency=(ab_diff, "collect_side_findings"), check_kept=_kept_fail,
        match=lambda _args, kwargs: kwargs.get("side") == "b")
    assert returned and not_returned
    assert failures == []


@_settrace_only
def test_r12_04_t7_rows_survive_k_at_every_collect_product_failures_line(tmp_path, monkeypatch):
    """R12-04 同類稽核（collect_product_failures）：t7-b 情境，在比較區包裝函式的每一行注入 K；T7 已返回者，
    B 的 FAIL 必須保住、外部呼叫恰一次。"""
    returned, failures, not_returned = _r12_04_dependency_sweep(
        tmp_path, monkeypatch, scenario="t7-b", qualname="_compare_round.<locals>.collect_product_failures",
        accept_frame=lambda _frame: True, dependency=(ab_verdict, "collect_product_failures"),
        check_kept=_kept_fail)
    assert returned and not_returned
    assert failures == []


@_settrace_only
def test_r12_04_fresh_instance_ownership_survives_k_at_every_acquire_line(tmp_path, monkeypatch):
    """R12-04 同類稽核（fresh_instance 的所有權）：B 取得 instance 的包裝函式每一行注入 K；fresh_instance 已返回
    者，該 instance 必須被登記並收尾（建立的每個 instance 都 cleanup 恰一次）。"""
    from tools.stage3 import dut_state

    def kept(ctx, _out_dir):
        if sorted(ctx["cleaned"]) != sorted(ctx["created"]):
            return [f"instance 未收尾：created={ctx['created']} cleaned={ctx['cleaned']}"]
        return []

    returned, failures, not_returned = _r12_04_dependency_sweep(
        tmp_path, monkeypatch, scenario="plain-b-fail", qualname="_run_side.<locals>.acquire_instance",
        accept_frame=lambda frame: getattr(frame.f_locals.get("progress"), "label", None) == "B",
        dependency=(dut_state, "fresh_instance"), check_kept=kept,
        match=lambda args, _kwargs: getattr(args[1], "label", None) == "B")
    assert returned and not_returned
    assert failures == []


# ---- R12-02：報告嘗試前的補記失敗消耗該次嘗試 ------------------------------------------------------------


def _fail_report_backfill(monkeypatch, exceptions):
    """_backfill_interrupts 第 1 次（共同出口）照原樣；之後第 n 次報告嘗試前的補記依序拋 exceptions[n-1]。"""
    original = ab_runner._backfill_interrupts
    calls = {"count": 0}

    def backfill(state):
        calls["count"] += 1
        index = calls["count"] - 2
        if 0 <= index < len(exceptions) and exceptions[index] is not None:
            raise exceptions[index]
        return original(state)

    monkeypatch.setattr(ab_runner, "_backfill_interrupts", backfill)
    return calls


@pytest.mark.parametrize("kind", [G, K, S])
def test_r12_02_report_backfill_failure_consumes_attempt_and_is_recorded(tmp_path, monkeypatch, kind):
    """R12-02：第 1 次報告嘗試前的補記失敗算作該次嘗試失敗並消耗這次嘗試（continue）；以 run.report_backfill
    入冊（G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、stop none、attempt 1；K／S 依 E1／E2）。第 2 次嘗試寫出
    報告：最終不是 PASS，報告含該事件；K／S 時重拋原物件，G 時正常返回同一判定。"""
    env = _env(tmp_path)
    injected, type_name = _differential_exception(kind)
    calls = _fail_report_backfill(monkeypatch, [injected])
    outcome = {}
    try:
        outcome["result"] = _run(tmp_path, env)
    except BaseException as exc:  # noqa: BLE001 - 檢查出口
        outcome["raised"] = exc
    assert calls["count"] >= 3
    report = _read_out_report(tmp_path)
    assert report["verdict"] != "PASS"
    event = next(event for event in report["events"] if event["point"] == "run.report_backfill")
    assert (event["attempt"], event["exception_type"]) == (1, type_name)
    if kind == G:
        assert (event["verdict"], event["reason_code"], event["stop"]) == (
            "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "none")
        assert (outcome["result"].verdict, outcome["result"].reason_code) == (report["verdict"], report["reason_code"])
        assert any(note.startswith("報告收尾第 1 次失敗：run.report_backfill: RuntimeError") for note in report["notes"])
    else:
        assert outcome.get("raised") is injected
        assert event["stop"] == "stop_run"


@pytest.mark.parametrize(("first", "second"), [(G, G), (K, G), (G, S)], ids=["g-g", "k-g", "g-s"])
def test_r12_02_report_backfill_failing_both_attempts_has_no_report(tmp_path, monkeypatch, first, second):
    """R12-02：第 1、2 次報告嘗試前的補記都失敗：沒有報告；有非一般例外時重拋最早的原物件，否則 RuntimeError。"""
    env = _env(tmp_path)
    first_exc, _ = _differential_exception(first)
    second_exc, _ = _differential_exception(second)
    _fail_report_backfill(monkeypatch, [first_exc, second_exc])
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    expected = first_exc if first != G else (second_exc if second != G else None)
    if expected is None:
        assert type(excinfo.value) is RuntimeError
    else:
        assert excinfo.value is expected
    assert not (tmp_path / "out" / "ab-report.json").exists()


# ---- R12-05：外洩白名單綁定實際來源 ------------------------------------------------------------------------

# 每個注入情境允許的（位置, 選擇器, 開頭, 來源識別, 次數）；位置是 notes（頂層）、sides（以 label 選側）或
# rounds（以 round 選輪）的 notes 陣列。解析成 JSON 陣列索引後逐筆核對，第三筆同前綴文字也會違規。
# T6 邊界情境不允許任何外洩。
_R11_02_ALLOWED = {
    "boundary-comparator": (),
    "boundary-release": (),
    "t5b-run-side": (("sides", "B", f"run_side: RuntimeError: {_R11_02_SENTINEL} ({{case_label}})",
                       "T5B SuiteRun.notes／B 側", 1),
                     ("rounds", 1, f"run_side: RuntimeError: {_R11_02_SENTINEL} ({{case_label}})",
                      "T5B SuiteRun.notes／第 1 輪", 1)),
    "t5b-endpoints-write": (("sides", "B", f"endpoints.json write failed: OSError: {_R11_02_SENTINEL} "
                                                "(cases: {case_label})", "T5B endpoints 寫入錯誤／B 側", 1),
                            ("rounds", 1, f"endpoints.json write failed: OSError: {_R11_02_SENTINEL} "
                                           "(cases: {case_label})",
                             "T5B endpoints 寫入錯誤／第 1 輪", 1)),
    "t3-required-cases": (("sides", "B", f"required cases invalid: {_R11_02_SENTINEL}",
                            "T3 verify_frozen 違規字串／B 側", 1),
                          ("rounds", 1, f"required cases invalid: {_R11_02_SENTINEL}",
                           "T3 verify_frozen 違規字串／第 1 輪", 1)),
    "t3-trusted-pair": (("notes", None, f"trusted pair map invalid: {_R11_02_SENTINEL}",
                         "T3 trusted pair map 驗證字串", 1),),
}


def _r11_02_allowed(name, env):
    manifest = ab_manifest.load_manifest(env.manifest, repo_root=env.repo)
    case_label = ",".join(str(value) for value in manifest.case_ids) or "suite"
    return tuple((where, selector, exact_text.format(case_label=case_label), source_id, count)
                 for where, selector, exact_text, source_id, count in _R11_02_ALLOWED[name])


def _r11_02_leak_findings(report, allowed):
    """逐個哨兵核對實際來源回傳的完整文字、位置、來源識別與預期次數。"""
    expected = {}
    locations = {}
    for where, selector, prefix, source_id, count in allowed:
        if where == "notes":
            container = "$.notes"
        elif where == "sides":
            matches = [index for index, side in enumerate(report.get("sides") or [])
                       if isinstance(side, dict) and side.get("label") == selector]
            for index in matches:
                container = f"$.sides[{index}].notes"
                key = (container, source_id, prefix)
                expected[key] = expected.get(key, 0) + count
                locations.setdefault(container, []).append((key, source_id, prefix))
        elif where == "rounds":
            matches = [index for index, item in enumerate(report.get("rounds") or [])
                       if isinstance(item, dict) and item.get("round") == selector]
            for index in matches:
                container = f"$.rounds[{index}].notes"
                key = (container, source_id, prefix)
                expected[key] = expected.get(key, 0) + count
                locations.setdefault(container, []).append((key, source_id, prefix))
        else:
            container = "$.notes"
        if where == "notes":
            key = (container, source_id, prefix)
            expected[key] = expected.get(key, 0) + count
            locations.setdefault(container, []).append((key, source_id, prefix))
    violations, matched = [], {}
    seen = {}
    for path, text, is_key in _sentinel_occurrences_with_keys(report):
        container, _, tail = path.rpartition("[")
        candidates = [] if is_key or not re.fullmatch(r"\d+\]", tail) else locations.get(container, [])
        hit = next((entry for entry in candidates if text == entry[2]), None)
        if hit is None:
            violations.append((path, text[:48]))
        else:
            key, source_id, _prefix = hit
            seen[key] = seen.get(key, 0) + 1
            sentinel_count = len(re.findall("r11-leak", text))
            if seen[key] > expected[key] * sentinel_count:
                violations.append((path, text[:48]))
            else:
                matched_key = (path, key)
                matched_instances = matched.setdefault("_instances", set())
                if matched_key not in matched_instances:
                    matched_instances.add(matched_key)
                    matched[source_id] = matched.get(source_id, 0) + 1
    if "_instances" in matched:
        del matched["_instances"]
    return violations, matched


def _sentinel_occurrences_with_keys(value, path="$"):
    found = []
    if isinstance(value, dict):
        for key, item in value.items():
            if isinstance(key, str):
                for _match in re.finditer("r11-leak", key):
                    found.append((f"{path}{{{key[:24]}}}", key, True))
            found += _sentinel_occurrences_with_keys(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            found += _sentinel_occurrences_with_keys(item, f"{path}[{index}]")
    elif isinstance(value, str):
        for _match in re.finditer("r11-leak", value):
            found.append((path, value, False))
    return found


def test_r12_05_leak_pinned_per_scenario_to_bound_sources(tmp_path, monkeypatch):
    """R12-05／R13-06 正向格：逐筆核對已知來源的位置、來源識別與次數；兩個已知來源交後續 PR。"""
    for name, install in _r11_02_scenarios():
        with monkeypatch.context() as patch:
            cell = tmp_path / name
            cell.mkdir()
            env = _env(cell)
            kwargs = install(patch, env)
            result = _run(cell, env, out_dir=cell / "out", **kwargs)
            report = json.loads(Path(result.report_path).read_text(encoding="utf-8"))
        violations, matched = _r11_02_leak_findings(report, _r11_02_allowed(name, env))
        assert violations == [], name
        expected_sources = {}
        for _where, _selector, _source_text, source_id, count in _r11_02_allowed(name, env):
            expected_sources[source_id] = expected_sources.get(source_id, 0) + count
        assert matched == expected_sources, name


def test_r12_05_leak_judge_rejects_third_source_using_known_prefix(tmp_path, monkeypatch):
    """R12-05 負向格一：第三來源（ab_verdict.combine 的 notes）回傳 ``run_side: RuntimeError: <哨兵>``，落在
    rounds[].notes。這個情境沒有任何允許來源，判斷函式必須判為違規（即使開頭與位置都和 T5B 情境相同）。"""
    env = _env(tmp_path)
    original = ab_verdict.combine

    def combine(*args, **kwargs):
        verdict, reason, notes = original(*args, **kwargs)
        return verdict, reason, [*notes, f"run_side: RuntimeError: {_R11_02_SENTINEL}"]

    monkeypatch.setattr(ab_verdict, "combine", combine)
    report = _report(_run(tmp_path, env))
    paths = [path for path, _text, _is_key in _sentinel_occurrences_with_keys(report)]
    assert any(path.startswith("$.rounds[") for path in paths), paths
    violations, _matched = _r11_02_leak_findings(report, ())
    assert violations


def test_r13_06_leak_judge_rejects_third_source_with_known_sources_present(tmp_path, monkeypatch):
    """R13-06：T5B 已知 SuiteRun.notes 仍在允許位置時，同位置多出的同前綴第三筆必須違規。"""
    env = _env(tmp_path)
    original_build = ab_runner._build_report

    def build(*args, **kwargs):
        report = original_build(*args, **kwargs)
        if report["rounds"]:
            report["rounds"][0]["notes"].append(f"run_side: RuntimeError: {_R11_02_SENTINEL}")
        return report

    monkeypatch.setattr(ab_runner, "_build_report", build)
    _install, install = next((item for item in _r11_02_scenarios() if item[0] == "t5b-run-side"))
    install(monkeypatch, env)
    report = _report(_run(tmp_path, env))
    violations, matched = _r11_02_leak_findings(report, _r11_02_allowed("t5b-run-side", env))
    assert matched == {"T5B SuiteRun.notes／B 側": 1, "T5B SuiteRun.notes／第 1 輪": 1}
    assert any(path.startswith("$.rounds[") for path, _text in violations), violations


def test_r14_03_leak_judge_rejects_third_sentinel_in_same_known_note(tmp_path):
    """已知來源文字仍存在時，同一 note 串接第三來源也必須逐個哨兵判為違規。"""
    env = _env(tmp_path)
    manifest = ab_manifest.load_manifest(env.manifest, repo_root=env.repo)
    known = f"run_side: RuntimeError: {_R11_02_SENTINEL} ({','.join(manifest.case_ids)})"
    report = {
        "notes": [],
        "sides": [{"label": "B", "notes": [known]}],
        "rounds": [{"round": 1, "notes": [f"{known}; third-source r11-leak"]}],
    }
    violations, matched = _r11_02_leak_findings(
        report, _r11_02_allowed("t5b-run-side", env),
    )
    assert matched == {"T5B SuiteRun.notes／B 側": 1}
    assert violations and all(path.startswith("$.rounds[") for path, _text in violations)


def test_r14_03_leak_judge_rejects_known_text_repeated_beyond_expected_count(tmp_path):
    """第三來源送出與已知來源一字不差的文字時，只能靠逐筆計數擋下：同一位置出現次數超過預期即違規。

    R14-03 改為比對完整文字後，文字不同的第三來源不靠計數也會被抓到；計數只剩這一種情況要守。
    變異 leak-count-unchecked（拿掉計數判斷）原本因此存活，本格補上其敏感度。
    """
    env = _env(tmp_path)
    manifest = ab_manifest.load_manifest(env.manifest, repo_root=env.repo)
    known = f"run_side: RuntimeError: {_R11_02_SENTINEL} ({','.join(manifest.case_ids)})"
    report = {"notes": [], "sides": [{"label": "B", "notes": [known, known]}], "rounds": []}
    violations, matched = _r11_02_leak_findings(report, _r11_02_allowed("t5b-run-side", env))
    assert matched == {"T5B SuiteRun.notes／B 側": 1}
    # 已知文字內每個哨兵各算一次違規；違規必須全部落在超出次數的第二筆，第一筆不得被判違規。
    paths = [path for path, _text in violations]
    assert paths and set(paths) == {"$.sides[0].notes[1]"}


def test_r12_05_leak_judge_rejects_known_text_outside_notes_and_in_keys(tmp_path):
    """R12-05 負向格二、三：已知來源的文字出現在 notes 以外的位置；哨兵出現在 JSON object 的 key。"""
    text = f"run_side: RuntimeError: {_R11_02_SENTINEL}"
    outside = {"notes": [], "rounds": [{"round": 1, "notes": []}],
               "sides": [{"label": "B", "notes": [], "release": {"error": text}}]}
    env = _env(tmp_path)
    violations, _matched = _r11_02_leak_findings(outside, _r11_02_allowed("t5b-run-side", env))
    assert [path for path, _text in violations] == [
        "$.sides[0].release.error", "$.sides[0].release.error",
    ]
    keyed = {"notes": [], "rounds": [], "sides": [{"label": "B", "notes": [], "extra": {_R11_02_SENTINEL: 1}}]}
    violations, _matched = _r11_02_leak_findings(keyed, _r11_02_allowed("t5b-run-side", env))
    assert len(violations) == 2 and all(path.startswith("$.sides[0].extra{") for path, _text in violations)


# ---- R12-06：去重鍵每一欄的辨識力 --------------------------------------------------------------------------

_R12_06_PRODUCT = {"side": "b", "case": "case-1", "source_ref": "r1-B/report/cases/case-1/comparison.json",
                   "round": 1}
_R12_06_PRODUCT_VARIANTS = {"side": "a", "case": "case-2", "source_ref": "r1-B/report/other.json", "round": 2}


@pytest.mark.parametrize("field", list(_R12_06_PRODUCT_VARIANTS))
def test_r12_06_product_dedup_key_distinguishes_each_field(field):
    """R12-06：產品去重鍵 (side, case, source_ref, round)：兩列只差 field 時各自入冊，各一筆 FAIL 事件與一筆來源列。"""
    state = ab_runner._RunState.create()
    first = dict(_R12_06_PRODUCT)
    second = {**first, field: _R12_06_PRODUCT_VARIANTS[field]}
    assert ab_runner._register_product_failure(state, first, point="round.collect_product_failures", round=1,
                                               side="B")
    assert ab_runner._register_product_failure(state, second, point="round.collect_product_failures", round=1,
                                               side="B")
    findings = [event for event in state.journal.events if event["kind"] == "finding"]
    assert len(findings) == 2
    assert len(state.product_failures) == 2


_R12_06_SAFETY = {"token": "B:case-1:zero_tx_on_reject", "round": 1, "report_ref": "r1-B/report"}
_R12_06_SAFETY_VARIANTS = {"token": "B:case-2:zero_tx_on_reject", "round": 2, "report_ref": "r2-B/report"}


@pytest.mark.parametrize("field", list(_R12_06_SAFETY_VARIANTS))
def test_r12_06_safety_dedup_key_distinguishes_each_field(field):
    """R12-06：safety 去重鍵 (token, round, report_ref)：兩列只差 field 時各自入冊，各一筆 FAIL 事件與一筆
    safety_findings 來源列。"""
    state = ab_runner._RunState.create()
    first = dict(_R12_06_SAFETY)
    second = {**first, field: _R12_06_SAFETY_VARIANTS[field]}
    for item in (first, second):
        assert ab_runner._register_safety_finding(state, item["token"], report_ref=item["report_ref"],
                                                  point="round.diff_l15", round=item["round"], side="B")
    findings = [event for event in state.journal.events if event["kind"] == "finding"]
    assert len(findings) == 2
    assert len(state.safety_findings) == 2


# ---- 例外處理稽核表（2026-12-03 第 12 輪追加，OD-112；守 R12-02 這一類） -----------------------------------
#
# ab_runner.py 中所有捕捉例外的處理段（含 except BaseException、指名類別、tuple、裸 except、
# contextlib.suppress、finally 內的 return／break／continue）。以「函式 qualname、捕捉型別原文、處理段第一個
# 敘述的原文（第一行）、同一函式同型別同原文的第幾次」定位，不用行號。分類：入冊事件／重拋／轉換後拋出／
# 刻意忽略；刻意忽略者附上證明「忽略後不會變成 PASS」的測試名稱。

_DEP = "接點為呼叫端的 point；G：INFRA_ERROR／呼叫端的 general_reason（harness_reason 時取受控原因碼）；K／S：E1／E2"
_IGNORED = "test_r12_audit_ignored_handler_never_turns_fail_into_pass"
_EXCEPTION_HANDLER_AUDIT = (
    ("_safe_type_name", "Exception", 'return "BaseException"', 1, "刻意忽略",
     "型別名稱讀取失敗只改用固定標籤；事件照常入冊", f"{_IGNORED}[safe-type-name]"),
    ("_harness_code", "Exception", "return None", 1, "刻意忽略",
     "原因碼登錄表讀取失敗時改用 general_reason；事件照常入冊為 INFRA", f"{_IGNORED}[harness-code]"),
    ("_diagnostic_message", "Exception", "return label", 1, "刻意忽略",
     "只影響兩次報告都失敗時 RuntimeError 的診斷文字；該出口本身就不是 PASS",
     "test_r10_03_catch_blocks_never_format_unprintable_exceptions"),
    ("_system_exit_code", "Exception", "return False, None", 1, "刻意忽略",
     "SystemExit.code 讀取失敗時只省略 exit_code；事件照常入冊", f"{_IGNORED}[system-exit-code]"),
    ("_call_dependency", "BaseException", "_record_interrupt(state, exc, point, round, side, attempt)", 1,
     "入冊事件", _DEP, ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.resolve")', 1,
     "轉換後拋出", "K／S 重拋原物件；G 轉成 HarnessError(HARNESS_MANIFEST_INVALID)", ""),
    ("run_ab.<locals>.secure_output", "FileExistsError",
     'raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在") from exc', 1,
     "轉換後拋出", "HarnessError(HARNESS_MANIFEST_INVALID)", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.mkdir")', 1,
     "轉換後拋出", "K／S 重拋原物件；G 轉成 HarnessError(HARNESS_MANIFEST_INVALID)", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.lstat")', 1,
     "轉換後拋出", "記為安全證明失敗；不安全時重拋最早原物件或轉成 HarnessError(HARNESS_MANIFEST_INVALID)", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.chmod")', 1,
     "入冊事件", "安全條件成立時主流程入冊 out_dir.chmod（G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、"
     "block_sides；K／S：E1／E2）；不成立時同上一列", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.lstat")', 2,
     "轉換後拋出", "同 out_dir.lstat 第 1 次", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.metadata")', 1,
     "轉換後拋出", "同 out_dir.lstat 第 1 次", ""),
    ("run_ab.<locals>.secure_output", "BaseException", '_record_interrupt(state, exc, "out_dir.rmdir")', 1,
     "轉換後拋出", "清理失敗只登記；接著重拋最早原物件或轉成 HarnessError(HARNESS_MANIFEST_INVALID)", ""),
    ("run_ab.<locals>.main_flow", "BaseException",
     '_record_interrupt(state, exc, "runner.run_side_call", round_number, label)', 1,
     "入冊事件", "runner.run_side_call；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、block_sides、round_abort；"
     "K／S：E1／E2", ""),
    ("run_ab.<locals>.main_flow", "BaseException", '_record_interrupt(state, exc, "round.projection", round_number)', 1,
     "入冊事件", "round.projection；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、block_sides；K／S：E1／E2", ""),
    ("run_ab.<locals>.main_flow", "BaseException", '_record_interrupt(state, exc, "round.projection", round_number)', 2,
     "入冊事件", "round.projection（輪來源補登）；同上一列", ""),
    ("run_ab.<locals>.guard", "BaseException", "_record_interrupt(state, exc, point)", 1,
     "入冊事件", "run.common_exit；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、none；K／S：E1／E2", ""),
    ("run_ab.<locals>.guard", "BaseException", "_record_interrupt(state, nested, point)", 1,
     "入冊事件", "入冊被打斷：原物件已登記，由 exception_backfill 補記", ""),
    ("run_ab.<locals>.repair_owned_sides", "BaseException",
     '_record_interrupt(state, exc, "run.finish_owned_side", progress.round, progress.label)', 1,
     "入冊事件", "run.finish_owned_side；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、block_sides、round_abort；"
     "K／S：E1／E2", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, exc, "run.report_backfill", attempt=report_attempt)', 1,
     "入冊事件", "run.report_backfill（R12-02，消耗本次報告嘗試）；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、"
     "none、run_only；K／S：E1／E2", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, nested, "run.report_backfill", attempt=report_attempt)', 1,
     "入冊事件", "入冊被打斷：由下一次嘗試的補記補上", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, exc, "run.result_reduce", attempt=report_attempt)', 1,
     "入冊事件", "run.result_reduce；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、none；K／S：E1／E2", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, nested, "run.result_reduce", attempt=report_attempt)', 1,
     "入冊事件", "入冊被打斷：由 exception_backfill 補記", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, fallback_exc, "run.result_reduce_fallback", attempt=report_attempt)', 1,
     "入冊事件", "run.result_reduce_fallback；同 run.result_reduce，並消耗本次嘗試", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     '_record_interrupt(state, nested, "run.result_reduce_fallback", attempt=report_attempt)', 1,
     "入冊事件", "入冊被打斷：由 exception_backfill 補記", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     "_record_interrupt(state, exc, report_point, attempt=report_attempt)", 1,
     "入冊事件", "run.report_build／run.report_dumps／run.result_projection／run.report_atomic_write；"
     "G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、none；K／S：E1／E2；消耗本次嘗試", ""),
    ("run_ab.<locals>.common_exit", "BaseException",
     "_record_interrupt(state, nested, report_point, attempt=report_attempt)", 1,
     "入冊事件", "入冊被打斷：由下一次嘗試的補記補上", ""),
    ("run_ab", "BaseException", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)", 1,
     "入冊事件", "驅動迴圈（except 本體只登記並暫存，處理在下一輪 try 內）：預安全階段重拋最早原物件或原樣傳出；"
     "主流程 run.unhandled（G：INFRA_ERROR、"
     "stop_run）；共同出口 run.common_exit（G：INFRA_ERROR、none）；K／S：E1／E2", ""),
    ("_report_ref", "Exception", "return fallback", 1, "刻意忽略",
     "只影響報告中的 report_ref 文字（固定形狀的後備值）；判定不讀它", f"{_IGNORED}[report-ref]"),
    ("_run_side.<locals>.finish_owned", "BaseException",
     "_record_interrupt(state, exc, point, round_number, label, stage_attempt)", 1,
     "入冊事件", "收尾各步的接點；G：INFRA_ERROR／HARNESS_RELEASE_UNCONFIRMED 等、block_sides；K／S：E1／E2", ""),
    ("_run_side.<locals>.collect_findings_once", "BaseException",
     '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 1,
     "入冊事件", "side.collect_findings_projection；G：INFRA_ERROR／HARNESS_COMPARATOR_ERROR、none；K／S：E1／E2", ""),
    ("_run_side.<locals>.collect_findings_once", "BaseException",
     '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 2,
     "入冊事件", "同上一列（單側補登被打斷）", ""),
    ("_run_side", "BaseException", '_record_interrupt(state, exc, "runner.run_side_call", round_number, label)', 1,
     "入冊事件", "runner.run_side_call；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、block_sides；K／S：E1／E2", ""),
    ("_run_side", "BaseException",
     '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 1,
     "入冊事件", "side.collect_findings_projection；同 collect_findings_once", ""),
    ("_run_side", "BaseException", '_record_interrupt(state, exc, "side.finish_owned", round_number, label)', 1,
     "入冊事件", "side.finish_owned；G：INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR、block_sides；K／S：E1／E2", ""),
    ("_collect_findings", "BaseException",
     '_record_interrupt(state, exc, "side.collect_findings", progress.round, progress.label, attempt)', 1,
     "入冊事件", "side.collect_findings；G：INFRA_ERROR／HARNESS_COMPARATOR_ERROR、none、run_only；"
     "K／S：E1／E2 並 abort 該側", ""),
    ("_output_files", "(TypeError, ValueError)", "inventory_error = True", 1, "入冊事件",
     "列冊不完整：record_inventory 入冊 run.output_inventory INFRA_ERROR／HARNESS_SUITE_INFRA_ERROR", ""),
    ("_output_files", "Exception", "inventory_error = True", 1, "入冊事件", "同上一列（走訪失敗）", ""),
    ("_output_files", "OSError", "inventory_error = True", 1, "入冊事件", "同上一列（子目錄 lstat）", ""),
    ("_output_files", "Exception", "inventory_error = True", 2, "入冊事件", "同上一列（附件雜湊與路徑檢查）", ""),
    ("_relative_text", "Exception", 'return "<path outside out_dir>"', 1, "刻意忽略",
     "只影響列冊診斷 note 的路徑文字；呼叫端已把列冊記為不完整", f"{_IGNORED}[relative-text]"),
    ("_tool_revision", "Exception", "return None", 1, "刻意忽略",
     "版本讀取失敗回 None；verify_frozen 依凍結規則處理缺版本（不得放行）", f"{_IGNORED}[tool-revision]"),
    ("_timestamp", "Exception", "pass", 1, "刻意忽略",
     "時鐘失敗改用 UTC 牆鐘；只影響時間欄位，判定不讀它", f"{_IGNORED}[timestamp]"),
)
_AUDIT_CATEGORIES = {"入冊事件", "重拋", "轉換後拋出", "刻意忽略"}


def _exception_handler_inventory():
    """以 AST 列出 ab_runner.py 中所有捕捉例外的處理段：(函式 qualname, 捕捉型別原文, 第一個敘述的第一行, 第幾次)。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    found = []

    def first_line(node):
        return ast.get_source_segment(source, node).splitlines()[0].strip()

    def visit(node, qualname):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = f"{qualname}.<locals>.{child.name}" if qualname else child.name
                visit(child, name)
                continue
            if isinstance(child, ast.ClassDef):
                visit(child, f"{qualname}.{child.name}" if qualname else child.name)
                continue
            if isinstance(child, ast.Try):
                for handler in child.handlers:
                    caught = ast.get_source_segment(source, handler.type) if handler.type is not None else "<bare>"
                    found.append((qualname, caught, first_line(handler.body[0])))
                for statement in child.finalbody:
                    for sub in ast.walk(statement):
                        if isinstance(sub, (ast.Return, ast.Break, ast.Continue)):
                            found.append((qualname, "finally", first_line(sub)))
            if isinstance(child, (ast.With, ast.AsyncWith)):
                for item in child.items:
                    text = ast.get_source_segment(source, item.context_expr)
                    if "suppress" in text:
                        found.append((qualname, "suppress", text))
            visit(child, qualname)

    visit(tree, "")
    counts = {}
    inventory = []
    for item in found:
        counts[item] = counts.get(item, 0) + 1
        inventory.append((*item, counts[item]))
    return inventory


def test_r12_audit_exception_handler_table_matches_source():
    """例外處理稽核表的守門（第 12 輪追加，OD-112）：新增處理段而沒進表就紅；表中項目找不到對應處理段也紅。"""
    assert _exception_handler_table_problems(_EXCEPTION_HANDLER_AUDIT, _exception_handler_inventory()) == []


def _exception_handler_table_problems(audit, inventory_rows):
    """稽核表與處理段清單的核對（可重用；a17-27 的合成負向樣本也用它）。"""
    problems = []
    table = {entry[:4] for entry in audit}
    if len(table) != len(audit):
        problems.append("稽核表有重複列")
    inventory = set(inventory_rows)
    problems.extend(f"處理段未進表：{item}" for item in sorted(inventory - table))
    problems.extend(f"表中項目找不到處理段：{item}" for item in sorted(table - inventory))
    for entry in audit:
        if entry[4] not in _AUDIT_CATEGORIES or not entry[5].strip():
            problems.append(f"分類或理由無效：{entry[:4]}")
        if entry[4] == "刻意忽略" and not (entry[6].startswith("test_") and entry[6].split("[")[0] in globals()):
            problems.append(f"刻意忽略缺證明測試：{entry[:4]}")
    return problems


class _NamelessMeta(type):
    @property
    def __name__(cls):  # noqa: D401 - 型別名稱讀取失敗的替身
        raise RuntimeError("type name unavailable")


class _NamelessError(RuntimeError, metaclass=_NamelessMeta):
    pass


class _CodelessExit(SystemExit):
    @property
    def code(self):
        raise RuntimeError("exit code unavailable")


def _audit_case(case, tmp_path, monkeypatch, env):
    """讓指定的刻意忽略處理段在真實執行中觸發；回傳 (觸發計數器, 預期最終 verdict 的檢查)。"""
    from tools.stage3 import reason_codes

    hits = {"count": 0}
    if case == "safe-type-name":
        original = ab_runner._safe_type_name

        def safe_type_name(exc):
            name = original(exc)
            if isinstance(exc, _NamelessError):
                hits["count"] += 1
                assert name == "BaseException"
            return name

        monkeypatch.setattr(ab_runner, "_safe_type_name", safe_type_name)
        _inject_exception_at(monkeypatch, env, "verdict.combine", _NamelessError(), round_number=1)
        return hits
    if case == "harness-code":
        def broken_registry():
            hits["count"] += 1
            raise RuntimeError("registry unavailable")

        _inject_exception_at(monkeypatch, env, "verdict.combine",
                             HarnessError("HARNESS_COMPARATOR_ERROR", "synthetic"), round_number=1)
        original_harness_code = ab_runner._harness_code

        def harness_code(exc):
            with monkeypatch.context() as inner:
                inner.setattr(reason_codes, "_load_registry", broken_registry)
                return original_harness_code(exc)

        monkeypatch.setattr(ab_runner, "_harness_code", harness_code)
        original_call = ab_runner._call_dependency

        def call_dependency(state, point, function, *args, **kwargs):
            if point == "round.combine":
                kwargs["harness_reason"] = True
            return original_call(state, point, function, *args, **kwargs)

        monkeypatch.setattr(ab_runner, "_call_dependency", call_dependency)
        return hits
    if case == "system-exit-code":
        exc = _CodelessExit()
        original = ab_runner._system_exit_code

        def system_exit_code(value):
            if value is exc:
                hits["count"] += 1
            return original(value)

        monkeypatch.setattr(ab_runner, "_system_exit_code", system_exit_code)
        _inject_exception_at(monkeypatch, env, "verdict.combine", exc, round_number=1)
        hits["raise"] = exc
        return hits
    if case in {"report-ref", "relative-text"}:
        caller = "_report_ref" if case == "report-ref" else "_relative_text"
        original = Path.relative_to

        def relative_to(self, *args, **kwargs):
            if sys._getframe(1).f_code.co_name == caller:
                hits["count"] += 1
                raise ValueError("synthetic relative_to failure")
            return original(self, *args, **kwargs)

        monkeypatch.setattr(Path, "relative_to", relative_to)
        if case == "relative-text":
            # 列冊時讓 r1-A 子目錄的 lstat 失敗：_output_files 以 _relative_text 組 note，列冊記為不完整。
            original_lstat = Path.lstat

            def lstat(self):
                if self.name == "r1-A" and sys._getframe(1).f_code.co_name == "_output_files":
                    raise OSError("synthetic directory lstat failure")
                return original_lstat(self)

            monkeypatch.setattr(Path, "lstat", lstat)
        return hits
    if case == "tool-revision":
        original_call = fakes_suites.SuitesRunner.__call__

        def call(self, argv, *args, **kwargs):
            if "rev-parse" in list(argv) and "--verify" in list(argv):
                hits["count"] += 1
                raise OSError("git unavailable")
            return original_call(self, argv, *args, **kwargs)

        monkeypatch.setattr(fakes_suites.SuitesRunner, "__call__", call)
        return hits
    if case == "timestamp":
        class BrokenWallClock(fakes.FakeClock):
            def iso(self):
                hits["count"] += 1
                raise RuntimeError("clock unavailable")

        hits["clock"] = BrokenWallClock()
        return hits
    raise AssertionError(case)


@pytest.mark.parametrize("case", ["safe-type-name", "harness-code", "system-exit-code", "report-ref",
                                  "relative-text", "tool-revision", "timestamp"])
def test_r12_audit_ignored_handler_never_turns_fail_into_pass(tmp_path, monkeypatch, case):
    """稽核表中「刻意忽略」的處理段：在 B 會有已核實產品 FAIL 的真實執行中讓它觸發，最終不會變成 PASS，且報告
    寫出。忽略只影響文字或時間欄位，或改用固定後備值，判定只讀事件，FAIL 保持 FAIL；tool-revision 的缺版本
    由 verify_frozen 擋下，最終為 INFRA_ERROR。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    hits = _audit_case(case, tmp_path, monkeypatch, env)
    outcome = {}
    try:
        outcome["result"] = _run(tmp_path, env, clock=hits.get("clock"))
    except BaseException as exc:  # noqa: BLE001 - SystemExit 情境要重拋
        outcome["raised"] = exc
    assert hits["count"] >= 1, case
    # 缺版本由 verify_frozen 擋下（INFRA、block_sides），B 的 FAIL 不會成立；其餘情況 FAIL 必須保住。
    expected = "INFRA_ERROR" if case == "tool-revision" else "FAIL"
    if "raise" in hits:
        assert outcome.get("raised") is hits["raise"]
    else:
        assert outcome["result"].verdict == expected
    report = _read_out_report(tmp_path)
    assert report["verdict"] == expected != "PASS"


# ==== 第 12 輪補丁（2026-12-03 編排者裁決 OD-112）：I9 收尾窗口、雙注入 handler 掃描 ===========================


@_settrace_only
@pytest.mark.parametrize("label", ["A", "B"])
def test_r12b_i9_cleanup_called_after_k_at_every_cleanup_line(tmp_path, monkeypatch, label):
    """I9（第 12 輪補丁）：在該側 cleanup 段（stage_cleanup、cleanup 包裝、point 為 side.cleanup 的
    _call_dependency）的每一行注入 K；fresh_instance 建立的每一個 instance 在 run_ab 結束時都已呼叫過
    cleanup_instance，且重拋 K。返回值保存後即視為已觀察返回，不再重做 cleanup。
    敏感度：變異 cleanup-flag-separate-statement。"""
    from tools.stage3 import dut_state

    def install(root, patch):
        env = _env(root)
        ctx = {"env": env, "out": root / "out", "created": [], "cleaned": []}
        original_fresh, original_cleanup = dut_state.fresh_instance, dut_state.cleanup_instance

        def fresh(*args, **kwargs):
            instance = original_fresh(*args, **kwargs)
            ctx["created"].append(id(instance))
            return instance

        def cleanup(instance, *args, **kwargs):
            ctx["cleaned"].append(id(instance))
            return original_cleanup(instance, *args, **kwargs)

        patch.setattr(dut_state, "fresh_instance", fresh)
        patch.setattr(dut_state, "cleanup_instance", cleanup)
        return ctx

    def accept(_ctx, frame):
        name = frame.f_code.co_qualname
        if name == "_call_dependency":
            return frame.f_locals.get("point") == "side.cleanup" and frame.f_locals.get("side") == label
        if name.endswith("finish_owned.<locals>.stage_cleanup") or name.endswith("stage_cleanup.<locals>.cleanup_instance"):
            return getattr(frame.f_locals.get("progress"), "label", None) == label
        return False

    def check(ctx, injected, outcome, _out):
        problems = [] if outcome.get("raised") is injected else ["重拋的不是 K"]
        counts = [ctx["cleaned"].count(instance_id) for instance_id in ctx["created"]]
        if not counts or any(count == 0 for count in counts):
            problems.append(f"I9：至少一個 instance 未 cleanup，counts={counts}")
        if any(count != 1 for count in counts):
            problems.append(f"I9：cleanup 呼叫不恰好一次，counts={counts}")
        return problems

    results = _sweep_lines(tmp_path, monkeypatch, install, accept=accept,
                           exception_factory=lambda: KeyboardInterrupt("K in cleanup"), check=check)
    assert len(results) >= 8
    unexpected = [(key[0], text, problems) for key, text, problems in results if problems]
    assert not unexpected, unexpected


# ---- 雙注入 handler 掃描 --------------------------------------------------------------------------------------


def _hscan_unsafe_out_dir(tmp_path, monkeypatch):
    env = _env(tmp_path)
    monkeypatch.setattr(ab_runner, "os", _posix_os_proxy())
    _patch_out_dir_stat(monkeypatch, tmp_path / "out", mode=0o755)
    return env


def _hscan_guard_g(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _inject_t6_fault(monkeypatch, "entry", "run.round_results_projection", RuntimeError("guard G"))
    return env


def _hscan_report_backfill_g(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _fail_report_backfill(monkeypatch, [RuntimeError("report backfill G")])
    return env


def _hscan_result_reduce_g(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _inject_exception_at(monkeypatch, env, "runner.final_result", RuntimeError("reduce G"))
    return env


def _hscan_reduce_and_fallback_g(tmp_path, monkeypatch):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    _inject_exception_at(monkeypatch, env, "runner.final_result", RuntimeError("reduce G"))
    _inject_exception_at(monkeypatch, env, "runner.final_result_fallback", RuntimeError("fallback G"))
    return env


def _hscan_finish_owned_g(tmp_path, monkeypatch):
    env = _env(tmp_path)
    original_setattr = ab_runner._SideProgress.__setattr__
    injected = {"done": False}

    def fail_finalized_once(progress, name, value):
        if name == "finalized" and value is True and not injected["done"]:
            injected["done"] = True
            raise RuntimeError("finish_owned G before finalization")
        return original_setattr(progress, name, value)

    monkeypatch.setattr(ab_runner._SideProgress, "__setattr__", fail_finalized_once)
    return env


def _hscan_side_registration_g(tmp_path, monkeypatch):
    env = _env(tmp_path)
    original = ab_runner._register_side_findings
    injected = {"done": False}

    def fail_first_registration(*args, **kwargs):
        if not injected["done"]:
            injected["done"] = True
            raise RuntimeError("first side registration G")
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_register_side_findings", fail_first_registration)
    return env


# 只為了讓某些 handler 的 try 本體執行而加的情境（都在故障模型內：依賴或 T6 自有運算拋 G，或安全條件不成立）。
_HSCAN_SCENARIOS = {
    "unsafe-out-dir": _hscan_unsafe_out_dir,
    "guard-g": _hscan_guard_g,
    "report-backfill-g": _hscan_report_backfill_g,
    "result-reduce-g": _hscan_result_reduce_g,
    "reduce-and-fallback-g": _hscan_reduce_and_fallback_g,
    "finish-owned-g": _hscan_finish_owned_g,
    "side-registration-g": _hscan_side_registration_g,
}
_HSCAN_ORDER = ("side-product-fail", "report-first-write-fails", "dependency-g", "cleanup-failure", "guard-g",
                "report-backfill-g", "result-reduce-g", "reduce-and-fallback-g", "finish-owned-g",
                "side-registration-g", "unsafe-out-dir", "all-pass", "comparison-safety-fail")

_HSCAN_G_FIRST = {
    ("run_ab.<locals>.repair_owned_sides",
     '_record_interrupt(state, exc, "run.finish_owned_side", progress.round, progress.label)', 1): "finish-owned-g",
    ("_run_side.<locals>.collect_findings_once",
     '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 2):
        "side-registration-g",
}
_HSCAN_UNREACHABLE = {}


_INTERRUPT_EXCEPTION_NAMES = frozenset({"BaseException", "KeyboardInterrupt", "SystemExit"})


def _handler_aliases(tree):
    """A-23：同一份原始碼中「名稱 = 運算式」的簡單別名（任何作用域；同名多次賦值全部保留）。"""
    aliases = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            aliases.setdefault(node.targets[0].id, []).append(node.value)
    return aliases


def _handler_catches_interrupts(type_node, aliases, depth=0):
    """A-23：以型別解析判斷 except 型別是否可能捕捉 K 或 S：裸 except、tuple、別名、直接指名都算。"""
    if type_node is None:
        return True
    if depth > 8:
        return True
    if isinstance(type_node, ast.Tuple):
        return any(_handler_catches_interrupts(item, aliases, depth + 1) for item in type_node.elts)
    if isinstance(type_node, ast.Name):
        if type_node.id in aliases:
            return any(_handler_catches_interrupts(value, aliases, depth + 1) for value in aliases[type_node.id])
        if type_node.id in _INTERRUPT_EXCEPTION_NAMES:
            return True
        builtin = getattr(builtins, type_node.id, None)
        return not (isinstance(builtin, type) and issubclass(builtin, Exception))
    if isinstance(type_node, ast.Attribute):
        if isinstance(type_node.value, ast.Name) and type_node.value.id == "builtins":
            return type_node.attr in _INTERRUPT_EXCEPTION_NAMES
        return True
    return True


def _baseexception_handlers(source=None):
    """AST：ab_runner.py（或指定原始碼）中所有可能捕捉 K／S 的 except 處理段（A-23 型別解析）。"""
    if source is None:
        source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    aliases = _handler_aliases(tree)
    found = []

    def visit(node, qualname):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                visit(child, f"{qualname}.<locals>.{child.name}" if qualname else child.name)
                continue
            if isinstance(child, ast.ClassDef):
                visit(child, f"{qualname}.{child.name}" if qualname else child.name)
                continue
            if isinstance(child, ast.Try):
                for handler in child.handlers:
                    if _handler_catches_interrupts(handler.type, aliases):
                        first = handler.body[0]
                        found.append({
                            "qualname": qualname,
                            "caught": ast.get_source_segment(source, handler.type) if handler.type else "<bare>",
                            "text": ast.get_source_segment(source, first).splitlines()[0].strip(),
                            "try": (child.body[0].lineno, child.body[-1].end_lineno),
                            "body": (handler.body[0].lineno, handler.body[-1].end_lineno),
                            "first": (first.lineno, first.end_lineno),
                        })
            visit(child, qualname)

    visit(tree, "")
    counts = {}
    for item in found:
        key = (item["qualname"], item["text"])
        counts[key] = counts.get(key, 0) + 1
        item["locator"] = (item["qualname"], item["text"], counts[key])
    return found


class _DoubleScan(_LineScan):
    """第一個中斷 K 在 key_k（含 scope 的單注入鍵）注入；K 被 handler H 的第一個敘述登記之後，記錄（或在 key_s
    注入 S）H 本體內、以及 H 呼叫的 ab_runner 函式內執行的行，直到 K 離開 H（H 的 frame 跑出本體範圍或返回）。"""

    def __init__(self, key_k, k_exc, handler, *, key_s=None, s_exc=None, output_dir=None, stop_lines=None,
                 caller_spec=None):
        super().__init__(key_k, k_exc, output_dir=output_dir)
        self.handler = handler
        # R19-01：handler 登記第一個中斷後正常返回呼叫端時（_HSCAN_CALLER_WINDOW），視窗在直接呼叫端 frame 延續到
        # 停止點（停止行本身計入）為止；停止點由呼叫端函式的 AST 求得（見 _hscan_caller_stop_lines）。
        self.caller_spec = caller_spec
        self.cframe = None
        self.cstop = frozenset()
        self.cstop_inclusive = True
        self.caller_start = None  # 進入呼叫端延續視窗時 window_keys 的長度（量測用）
        # R18-03：延後處理的 handler（驅動迴圈）。視窗不在 handler 本體內結束，而是持續到 handler frame 執行到
        # 停止行（呼叫下一個階段或 break）為止；stop_lines 是那些行號。
        self.stop_lines = frozenset(stop_lines) if stop_lines is not None else None
        self.key_s, self.s_exc = key_s, s_exc
        self.window_keys = []
        self._window_seen = set()
        self.phase = "before"
        self.hframe = None
        self.injected_s = False
        # 已知限制五的豁免實際濾掉的違反（固定格斷言「被豁免的違規確實出現」；全量掃描統計用）。
        self.l5_exempted = []

    def record_hook(self, original):
        def record(state, exc, point, *args, **kwargs):
            caller = sys._getframe(1)
            result = original(state, exc, point, *args, **kwargs)
            first, last = self.handler["first"]
            if (self.phase == "before" and exc is self.exception
                    and caller.f_code.co_qualname == self.handler["qualname"] and first <= caller.f_lineno <= last):
                self.phase = "window"
                self.hframe = caller
                sys.settrace(self._global)
                caller.f_trace = self._local
            return result

        return record

    def _local(self, frame, event, arg):
        if self.phase not in ("window", "caller", "pending"):
            return super()._local(frame, event, arg)
        if frame is self.hframe and event == "return" and self.phase in ("window", "pending"):
            caller = frame.f_back
            while caller is not None and caller.f_code.co_filename != _AB_RUNNER_CODE_FILE and caller.f_back is not None \
                    and caller.f_code.co_filename == __file__:
                caller = caller.f_back  # 測試替身（例如計數包裝）夾在中間時，直接呼叫端是替身背後的產品 frame
            if (self.caller_spec is not None and caller is not None
                    and caller.f_code.co_filename == _AB_RUNNER_CODE_FILE):
                # R19-01：handler 正常返回呼叫端；視窗延續到呼叫端的停止點（追蹤裝到直接呼叫端 frame）。
                self.phase = "caller"
                self.caller_start = len(self.window_keys)
                self.cframe = caller
                self.cstop = _hscan_caller_stop_lines(caller.f_code, self.caller_spec)
                self.cstop_inclusive = bool(self.caller_spec["stop_inclusive"])
                caller.f_trace = self._local
                return self._local
            self.phase = "after"
            return None
        if frame is self.cframe and event == "return" and self.phase == "caller":
            self.phase = "after"
            return None
        if self.phase == "pending" or event != "line":
            return self._local
        body_first, body_last = self.handler["body"]
        if (self.phase == "window" and self.stop_lines is None and frame is self.hframe
                and not body_first <= frame.f_lineno <= body_last):
            if self.caller_spec is not None:
                # 返回型 handler 離開本體（例如 `with` 的離開行、guard 的 `continue` 回到迴圈）：本體之外的行不屬視窗，
                # 但 handler 仍可能正常返回呼叫端，所以只等它的 return 事件（R19-01）。
                self.phase = "pending"
                return self._local
            self.phase = "after"
            return None
        if (self.phase == "caller" and not self.cstop_inclusive and frame is self.cframe
                and frame.f_lineno in self.cstop):
            self.phase = "after"  # 停止行不計入視窗（登錄列的 stop_inclusive 為 False）
            return None
        # A-30：視窗鍵與單注入一致，帶事件 scope（round、side、point、attempt）；同一行在不同 scope 各自取樣。
        window_scope = ab_runner._EVENT_CONTEXT.get()
        key = (frame.f_code.co_qualname, frame.f_lineno, window_scope)
        if key in self._window_seen:
            return self._local
        self._window_seen.add(key)
        self.window_keys.append(key)
        # key_s 為兩元素 (函式, 行號) 時比對該行第一次出現（不分 scope）；三元素時 scope 也必須相符。
        if (key == self.key_s or (self.key_s is not None and len(self.key_s) == 2 and key[:2] == self.key_s)) \
                and not self.injected_s:
            self.injected_s = True
            self.injection_frame = frame
            if self.on_inject is not None:
                self.on_inject()
            self.phase = "after"
            raise self.s_exc
        if (self.phase == "window" and self.stop_lines is not None and frame is self.hframe
                and frame.f_lineno in self.stop_lines):
            self.phase = "after"  # 停止行本身已記入視窗與可注入；其後是下一個階段，不再屬於延後處理
            return None
        if self.phase == "caller" and frame is self.cframe and frame.f_lineno in self.cstop:
            self.phase = "after"  # 呼叫端延續視窗的停止行（下一個完成標記或下一個受保護呼叫）本身計入
            return None
        return self._local


def _hscan_first_exception(first):
    """R18-01：雙注入的第一個中斷可選 K 或 S；S 先到時第二個預設為 K。回傳 (第一個, 第二個預設)。"""
    if first == "S":
        return SystemExit(12), KeyboardInterrupt("handler scan second K")
    assert first == "K", first
    return KeyboardInterrupt("handler scan K"), SystemExit(11)


def _hscan_run(tmp_path, monkeypatch, scenario, handler, key_k, *, key_s=None, before_judge=None, record=None,
               s_exc=None, first="K"):
    """一次雙注入（key_s 為 None 時只記錄 H 的視窗）；回傳 (scan, 違反)。first 是第一個中斷的種類（K 或 S）。

    「注入時應已看到證明」以第一個注入點 key_k 在記錄階段的值為準（record.proof_at_key），不比較行號。
    """
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path, patch, scenario)
        k_exc, default_second = _hscan_first_exception(first)
        scan = _DoubleScan(key_k, k_exc, handler, key_s=key_s, s_exc=default_second if s_exc is None else s_exc,
                           output_dir=tmp_path / "out", stop_lines=_hscan_deferred_stop_lines(handler),
                           caller_spec=_HSCAN_CALLER_WINDOW.get(handler["locator"]))
        scan.expected_proof = getattr(record, "proof_at_key", None)
        patch.setattr(ab_runner, "_record_interrupt", scan.record_hook(ab_runner._record_interrupt))

        def on_inject():
            _scan_capture_injection_facts(flags, scan, captured)

        scan.on_inject = on_inject
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 檢查出口物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        flags["monitor_heartbeat_ok"] = scan.monitor_heartbeat_ok
        flags["created_output_identity"] = scan.created_output_identity = flags.get("created_output_identity")
        flags["output_dir"] = scan.output_dir
        _scan_finalize_security_samples(flags, scan)
        flags["secured_observed"] = flags.get("secured_observed", flags.get("secured_at_injection", False))
        heartbeat = _scan_heartbeat_violations(scan)
        if heartbeat:
            return scan, heartbeat
        if key_s is not None and not scan.injected_s:
            return scan, ["0:S 未注入"]
        if before_judge is not None:
            before_judge(flags, outcome, tmp_path / "out")
        found = _scan_violations(outcome, k_exc, flags, calls, captured, tmp_path / "out")
        if key_s is not None:
            # 已知限制五：第二個中斷落在驅動迴圈最外層的回邊與離開點時，以弱化條件判定（單注入與其他 handler 不適用）。
            found, scan.l5_exempted = _hscan_l5_judge(
                handler, key_s, outcome, found, k_exc, default_second if s_exc is None else s_exc, tmp_path / "out",
                renamed=bool(flags.get("renamed_at_injection")))
        return scan, found


def _hscan_find_entries(tmp_path, monkeypatch, handler, recordings, *, all_entries=False, by_line=False, run=None,
                        record=None, first="K"):
    """找讓 K 被 handler 接住的單注入入口：依 _HSCAN_ORDER 的情境，取 H 的 try 本體內的行。

    固定子集（all_entries=False）：每個情境只試前三個候選、取第一個成功的入口就停。
    全量（all_entries=True，A-20）：每個情境的每個候選都各自記錄視窗，所有可達入口都回傳；by_line=True 時
    同一情境同一行的不同 scope 只取第一個（入口分母改以「情境、行」計，成本較低）。
    回傳 ([(情境, 鍵, 視窗行), ...], 試過的候選數)。run、record 供測試以替身取代。"""
    run = _hscan_run if run is None else run
    record = _scan_record if record is None else record
    first_kind = first
    first, last = handler["try"]
    # 替身 run 不認得 first；只有 S 先到時才傳（R18-01：S 先到的入口與視窗以 S 先到的記錄另行求得）。
    run_kwargs = {} if first_kind == "K" else {"first": first_kind}
    g_scenario = _HSCAN_G_FIRST.get(handler["locator"])
    entries, tried = [], 0
    for scenario in _HSCAN_ORDER:
        if scenario in _HSCAN_G_FIRST.values() and scenario != g_scenario:
            continue
        if scenario not in recordings:
            recordings[scenario] = record(tmp_path / f"rec-{scenario}", monkeypatch, scenario)
        candidates = [key for key in recordings[scenario].keys
                      if key[0] == handler["qualname"] and first <= key[1] <= last]
        deferred = _HSCAN_DEFERRED.get(handler["locator"])
        if deferred is not None:
            # R18-03：延後處理 handler 的入口是「第一個 K 打在不受 guard 保護、會逸出到該 handler 的行」，
            # 這些行多半在階段函式（secure_output、main_flow、common_exit）內，所以候選含所有巢狀函式的鍵；
            # 能否逸出由實際執行（K 是否被該 handler 登記）決定。固定子集只試登錄的代表行。
            nested = [key for key in recordings[scenario].keys
                      if key[0].startswith(handler["qualname"] + ".<locals>.")]
            if all_entries:
                # 成本：每個候選一次完整的追蹤執行（約 2 秒）；全量模式只在全 PASS 情境納入巢狀候選（約 300 個）。
                candidates = candidates + (nested if scenario == _HSCAN_PASS_SCENARIO else [])
            else:
                candidates = [key for suffix, text in deferred["fixed_entries"] for key in nested
                              if key[0].endswith(suffix) and _line_text(key[1]) == text][:len(deferred["fixed_entries"])]
        if all_entries and by_line:
            candidates = list({key[1]: key for key in reversed(candidates)}.values())[::-1]
        for attempt, key in enumerate(candidates if all_entries or deferred is not None else candidates[:3]):
            cell = tmp_path / f"find-{scenario}-{attempt}-{handler['first'][0]}"
            cell.mkdir(parents=True)
            scan, _found = run(cell, monkeypatch, scenario, handler, key, record=recordings[scenario], **run_kwargs)
            shutil.rmtree(cell, ignore_errors=True)
            tried += 1
            if scan.phase != "before":
                entries.append((scenario, key, list(scan.window_keys)))
                if not all_entries and deferred is None:
                    return entries, tried
        if entries and not all_entries:
            return entries, tried
    return entries, tried


def _hscan_find_entry(tmp_path, monkeypatch, handler, recordings):
    """固定子集用：第一個成功入口；回傳 (情境, 鍵, 視窗行) 或 None。"""
    entries, _tried = _hscan_find_entries(tmp_path, monkeypatch, handler, recordings)
    return entries[0] if entries else None


_HSCAN_PASS_SCENARIO = "all-pass"


def _hscan_select_targets(locator, entry_number, scenario, window, *, s_per_handler=None, s_per_extra_entry=None,
                          pass_full_window=False):
    """第二個中斷的注入目標：第一個入口取 s_per_handler 格（None 為全視窗），其餘入口取 s_per_extra_entry 格；
    R17-V1：pass_full_window 時，全 PASS 情境的每個入口（含非第一入口）都注入完整視窗。不變式 6 只可能在
    磁碟上出現 PASS 的情境違反，這些入口的視窗不得抽樣。"""
    cap = s_per_handler if entry_number == 0 or s_per_extra_entry is None else s_per_extra_entry
    if pass_full_window and scenario == _HSCAN_PASS_SCENARIO:
        cap = None
    if cap is None:
        return list(window)
    return random.Random(f"{locator}-{entry_number}-1203").sample(window, min(cap, len(window)))


def _hscan_parse_shard(value):
    """SERIALWRAP_AB_FULL_HSCAN_SHARD=i/n：回傳 (i, n)；未設定為 (0, 1)；格式錯誤或超出範圍直接拒絕。"""
    if not value:
        return 0, 1
    index_text, sep, count_text = value.partition("/")
    if not sep or not index_text.isdigit() or not count_text.isdigit():
        raise ValueError(f"分片格式必須是 i/n：{value!r}")
    index, count = int(index_text), int(count_text)
    if count < 1 or not 0 <= index < count:
        raise ValueError(f"分片超出範圍：{value!r}")
    return index, count


def _hscan_shard_handlers(handlers, shard):
    """以 handler 索引 `index % n == i` 分片。"""
    index, count = shard
    return [handler for position, handler in enumerate(handlers) if position % count == index]


_HSCAN_FIRSTS = ("K", "S")


def _hscan_units(handlers):
    """R18-01：分片單位是（handler 索引，第一個中斷種類）的序列：(0,K)、(0,S)、(1,K)、(1,S)…"""
    return [(handler_index, first) for handler_index in range(len(handlers)) for first in _HSCAN_FIRSTS]


def _hscan_shard_units(handlers, shard):
    """以單位序列的索引 `position % n == i` 分片；回傳 [(handler, first)]，讓大 handler 的 K、S 落在不同分片。"""
    index, count = shard
    return [(handlers[handler_index], first)
            for position, (handler_index, first) in enumerate(_hscan_units(handlers)) if position % count == index]


def _hscan(tmp_path, monkeypatch, handlers, *, s_per_handler=None, all_entries=False, details=None,
           run=None, record=None, by_line=False, s_per_extra_entry=None, pass_full_window=False, first="K",
           measure_only=False):
    """雙注入掃描。details（清單）會附加每個 handler 的分母與實際注入數（A-20、A-31）。first 是第一個中斷的
    種類（K 或 S）；measure_only 只記錄入口與視窗、不注入第二個中斷（量測格數用）。"""
    run = _hscan_run if run is None else run
    run_kwargs = {} if first == "K" else {"first": first}
    recordings = {}
    coverage, violations, cells = [], [], 0
    for index, handler in enumerate(handlers):
        entries, tried = _hscan_find_entries(tmp_path / f"h{index}", monkeypatch, handler, recordings,
                                             all_entries=all_entries, by_line=by_line, run=run, record=record,
                                             first=first)
        row = {"locator": handler["locator"], "first": first, "candidates": tried, "entries": [], "l5_exempt_cells": 0}
        if details is not None:
            details.append(row)
        if not entries:
            coverage.append((handler["locator"], None, 0))
            continue
        coverage.append((handler["locator"], entries[0][0], len(entries[0][2])))
        for entry_number, (scenario, key_k, window) in enumerate(entries):
            targets = _hscan_select_targets(
                handler["locator"], entry_number, scenario, window, s_per_handler=s_per_handler,
                s_per_extra_entry=s_per_extra_entry, pass_full_window=pass_full_window)
            entry_row = {"scenario": scenario, "key_k": key_k, "window": len(window),
                         "targets": len(targets), "injected": 0}
            row["entries"].append(entry_row)
            if measure_only:
                continue
            for number, key_s in enumerate(targets):
                cell = tmp_path / f"h{index}" / f"e{entry_number}s{number}"
                cell.mkdir(parents=True)
                scan, found = run(cell, monkeypatch, scenario, handler, key_k, key_s=key_s,
                                  record=recordings[scenario], **run_kwargs)
                shutil.rmtree(cell, ignore_errors=True)
                cells += 1
                entry_row["injected"] += 1 if scan.injected_s else 0
                row["l5_exempt_cells"] += 1 if getattr(scan, "l5_exempted", None) else 0
                if found:
                    violations.append((handler["locator"], key_s, _line_text(key_s[1]), found))
    return coverage, violations, cells


def _hscan_coverage_violations(handlers, details, unreachable, no_window=None):
    """A-31：每個應掃的 handler 必須有可達入口、S 視窗非空，且各入口的實際注入數等於分母；
    不可達者必須登錄於 unreachable，而且確實沒有命中；本體只有登記敘述的 handler 登錄於 no_window，
    必須可達且視窗確實為空。回傳違反字串清單。"""
    problems = []
    no_window = {} if no_window is None else no_window
    rows = {row["locator"]: row for row in details}
    for handler in handlers:
        locator = handler["locator"]
        row = rows.get(locator)
        if locator in no_window:
            if row is None or not row["entries"]:
                problems.append(f"A31:證據不足：{locator} 沒有可達入口")
            elif any(entry["window"] for entry in row["entries"]):
                problems.append(f"A31:{locator} 登錄為無視窗卻有視窗")
            continue
        if locator in unreachable:
            if row is not None and row["entries"]:
                problems.append(f"A31:{locator} 登錄為不可達卻有入口")
            continue
        if row is None or not row["entries"]:
            problems.append(f"A31:證據不足：{locator} 沒有可達入口")
            continue
        for entry in row["entries"]:
            if not entry["window"]:
                problems.append(f"A31:證據不足：{locator} 在 {entry['scenario']} 的 S 視窗為空")
            if entry["injected"] != entry["targets"] or entry["targets"] < 1:
                problems.append(f"A31:{locator} 在 {entry['scenario']} 注入數 {entry['injected']} "
                                f"不等於分母 {entry['targets']}")
    return problems


# A-31：本體只有一個登記敘述（`_record_interrupt(...)`，可帶同一行的暫存）的 handler。登記之後沒有任何
# Python 行邊界，所以第二個中斷沒有可注入的視窗；登記敘述內部的到達點屬已知限制一與單注入 K／S 的涵蓋。
# 必須與 AST 形狀一致（見 _hscan_no_window_problems）。
_HSCAN_NO_WINDOW = {
    ("run_ab.<locals>.secure_output", '_record_interrupt(state, exc, "out_dir.rmdir")', 1):
        "本體只有登記敘述，登記後沒有行邊界",
    ("run_ab.<locals>.common_exit", '_record_interrupt(state, nested, "run.report_backfill", attempt=report_attempt)', 1):
        "本體只有登記敘述，登記後沒有行邊界",
    ("run_ab.<locals>.common_exit", '_record_interrupt(state, nested, "run.result_reduce", attempt=report_attempt)', 1):
        "本體只有登記敘述，登記後沒有行邊界",
    ("run_ab.<locals>.common_exit", '_record_interrupt(state, nested, "run.result_reduce_fallback", attempt=report_attempt)', 1):
        "本體只有登記敘述，登記後沒有行邊界",
    ("run_ab.<locals>.common_exit", '_record_interrupt(state, nested, report_point, attempt=report_attempt)', 1):
        "本體只有登記敘述，登記後沒有行邊界",
}

# R18-03：驅動迴圈的 handler 本體只有登記敘述（同一行暫存；位元組碼時窗屬已知限制四，R13-02 探針），處理被延到
# 下一輪 `if caught:` 區塊。那段延後處理有多個行邊界（取出逸出例外、判斷是否已 SECURED、切換階段、入冊
# run.unhandled／run.common_exit、計算重新進入次數），所以它的視窗是：第一個中斷被登記之後，到下一輪
# `if caught:` 區塊處理完、呼叫下一個階段（或 break）為止所執行的每一行。fixed_entries 是固定子集用的代表入口
# （qualname 結尾、行原文）：共同出口不受 guard 保護的行（重新進入共同出口的路徑），與 SECURED 之後的
# `return output_secured`（審查者 M1 的情境）。
_HSCAN_DEFERRED = {
    ("run_ab", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)", 1): {
        "reason": "本體只有登記敘述，處理延到下一輪 if caught: 區塊；視窗到下一個階段呼叫或 break 為止",
        "start_text": "if caught:",
        "end_texts": ("secure_output()", "main_flow()", "common_exit()"),
        "fixed_entries": ((".common_exit", 'exit_done.add("repair")'),
                          (".secure_output", "return output_secured")),
    },
}


def _hscan_deferred_loop(handler, source=None):
    """AST：延後處理 handler 所在的驅動迴圈（`while` 敘述）；回傳 (原始碼, 迴圈節點或 None)。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8") if source is None else source
    tree = ast.parse(source)
    for function in ast.walk(tree):
        if isinstance(function, ast.FunctionDef) and function.name == handler["qualname"].split(".")[-1]:
            for node in ast.walk(function):
                if (isinstance(node, ast.While) and node.lineno <= handler["try"][0]
                        and handler["try"][1] <= node.end_lineno):
                    return source, node
    return source, None


def _hscan_deferred_breaks(loop):
    """屬於這個迴圈本身（不含巢狀迴圈與函式）的 break 敘述。"""
    found, stack = [], list(loop.body)
    while stack:
        node = stack.pop()
        if isinstance(node, ast.Break):
            found.append(node)
        elif not isinstance(node, (ast.While, ast.For, ast.FunctionDef, ast.ClassDef)):
            stack.extend(ast.iter_child_nodes(node))
    return found


@functools.lru_cache(maxsize=8)
def _hscan_deferred_stop_lines_for(locator, try_range, qualname):
    spec = _HSCAN_DEFERRED[locator]
    source, loop = _hscan_deferred_loop({"try": try_range, "qualname": qualname})
    lines = {item.lineno for item in _hscan_deferred_breaks(loop)}
    for node in ast.walk(loop):
        if isinstance(node, ast.Expr) and ast.get_source_segment(source, node) in spec["end_texts"]:
            lines.add(node.lineno)
    return frozenset(lines)


def _hscan_deferred_stop_lines(handler):
    """延後處理視窗的停止行：登錄的階段呼叫敘述與迴圈自己的 break；非延後處理的 handler 回 None。"""
    if handler["locator"] not in _HSCAN_DEFERRED:
        return None
    return _hscan_deferred_stop_lines_for(handler["locator"], handler["try"], handler["qualname"])


# R19-01（第 19 輪）：handler 登記第一個中斷後「正常返回呼叫端」的延續視窗。
# 雙注入視窗原本在 handler 的 frame 返回時結束，所以 handler 吞掉第一個中斷、返回呼叫端之後，呼叫端在「保存返回值、
# 設完成標記」之前的行永遠不是第二次注入的目標（審查者 R19-01：列冊入冊的 guard 返回後兩行）。返回型 handler 就是
# 本體含明確 `return` 的 handler（AST 求得；本體只會重拋、只會在同一個 frame 延續的不屬此類）。登錄表為每個返回型
# handler 登錄停止點的形狀：視窗在直接呼叫端 frame 延續到「下一個 `exit_done.add(...)`、或下一個登錄的受保護呼叫、
# 或呼叫端 frame 返回」三者先到者，停止行本身計入；停止行由呼叫端函式的 AST 求得，不寫行號。
# 只延續到直接呼叫端：更外層的呼叫端（例如 `stage_cleanup` 補做呼叫行，在 `dependency` 包裝的上一層）不在視窗內，
# 也不是任何 handler 自己的視窗，單注入到不了（第二個中斷只在第一個之後才可達）。這些位置由兩部分涵蓋：
# 封閉稽核的逐點表（`_R20_POINT_AUDIT`，每個提交原語、notes 寫入與外部收尾呼叫都登錄並逐點論證）與
# 逐列的直接測試（`test_r20_cleanup_row_*`、`test_r20_finish_owned_*`：進入前／進入後的中斷各 0～2 個）。
_HSCAN_CALLER_WINDOW = {
    ("run_ab.<locals>.guard", "_record_interrupt(state, exc, point)", 1): {
        "reason": "guard 吞掉中斷並返回事件列；呼叫端在保存返回值與設完成標記之間的行（共同出口各段）是第二個中斷的目標",
        "stop_calls": ("guard",),
        "exit_done": True,
        "stop_inclusive": True,
    },
    ("_call_dependency", "_record_interrupt(state, exc, point, round, side, attempt)", 1): {
        "reason": "依賴包裝吞掉中斷並返回 (False, 例外, 事件列)；呼叫端解包後到保存結果、設旗標之間的行是第二個中斷的目標",
        "stop_calls": ("_call_dependency", "dependency", "guard"),
        "exit_done": False,
        # 下一個依賴呼叫行是「補做」本身的進入行；停止行計入視窗（協調者裁定 (b)）：第二個中斷落在補做進入之前就是
        # 補做被中斷，判斷器改驗 s3.md 第 15 輪第 3 項的衍生結果（見 _scan_missing_redo_violations）。
        "stop_inclusive": True,
    },
}


def _hscan_function_nodes(tree):
    return [node for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))]


def _hscan_statements(function):
    """函式本身的敘述（含複合敘述的巢狀本體），不進入巢狀函式、lambda 與類別。"""
    stack = list(function.body)
    while stack:
        node = stack.pop()
        yield node
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        for field in ("body", "orelse", "finalbody"):
            stack.extend(item for item in getattr(node, field, []) if isinstance(item, ast.stmt))
        stack.extend(item for handler in getattr(node, "handlers", []) for item in handler.body)
        stack.extend(item for case in getattr(node, "cases", []) for item in case.body)


def _hscan_statement_exprs(node):
    """敘述自己會在該行求值的運算式：簡單敘述整句，複合敘述只取標頭（test、iter、with 項目）。"""
    if isinstance(node, (ast.If, ast.While)):
        return [node.test]
    if isinstance(node, (ast.For, ast.AsyncFor)):
        return [node.iter]
    if isinstance(node, (ast.With, ast.AsyncWith)):
        return [item.context_expr for item in node.items]
    if isinstance(node, (ast.Try, ast.Match, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
        return []
    return [node]


def _hscan_stop_statement_lines(function, spec):
    """呼叫端函式中，符合登錄停止形狀的敘述行：呼叫登錄的受保護函式（stop_calls）、`exit_done.add(...)`。"""
    lines = set()
    for node in _hscan_statements(function):
        for expr in _hscan_statement_exprs(node):
            for sub in ast.walk(expr):
                if not isinstance(sub, ast.Call):
                    continue
                if isinstance(sub.func, ast.Name) and sub.func.id in spec["stop_calls"]:
                    lines.add(node.lineno)
                if (spec["exit_done"] and isinstance(sub.func, ast.Attribute) and sub.func.attr == "add"
                        and isinstance(sub.func.value, ast.Name) and sub.func.value.id == "exit_done"):
                    lines.add(node.lineno)
    return frozenset(lines)


@functools.lru_cache(maxsize=64)
def _hscan_caller_stop_lines_for(first_line, name, stop_calls, exit_done):
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    spec = {"stop_calls": stop_calls, "exit_done": exit_done}
    for function in _hscan_function_nodes(ast.parse(source)):
        if function.name == name and function.lineno == first_line:
            return _hscan_stop_statement_lines(function, spec)
    return frozenset()  # lambda 等沒有自己的敘述：呼叫端 frame 一返回視窗就結束


def _hscan_caller_stop_lines(code, spec):
    """呼叫端 frame 的停止行（呼叫端的 code object 對應到產品 AST 的函式）。"""
    return _hscan_caller_stop_lines_for(code.co_firstlineno, code.co_name, tuple(spec["stop_calls"]),
                                        bool(spec["exit_done"]))


def _hscan_returning_handlers(handlers, source=None):
    """AST：本體（不含巢狀函式）含明確 `return` 的 handler 定位；這些 handler 吞掉中斷後正常返回呼叫端。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8") if source is None else source
    tree = ast.parse(source)
    firsts = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Try):
            for clause in node.handlers:
                firsts[clause.body[0].lineno] = clause
    found = set()
    for handler in handlers:
        clause = firsts.get(handler["first"][0])
        if clause is None:
            continue
        stack = list(clause.body)
        while stack:
            node = stack.pop()
            if isinstance(node, ast.Return):
                found.add(handler["locator"])
                break
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef)):
                stack.extend(ast.iter_child_nodes(node))
    return found


def _hscan_caller_window_problems(registry, handlers, source=None):
    """R19-01：呼叫端延續視窗登錄表的 AST 核對。登錄的 handler 必須是產品中真實存在的返回型 handler 且附理由；
    停止形狀至少一種；每個登錄的受保護函式在產品中恰好定義一次（不唯一就回報）且至少有一個呼叫點（缺停止點就回報）；
    `exit_done` 停止形狀需要產品真有 `exit_done.add(...)`；產品中的返回型 handler 都必須已登錄。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8") if source is None else source
    tree = ast.parse(source)
    functions = _hscan_function_nodes(tree)
    calls = [node for node in ast.walk(tree) if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)]
    exit_done_adds = [node for node in ast.walk(tree) if isinstance(node, ast.Call)
                      and isinstance(node.func, ast.Attribute) and node.func.attr == "add"
                      and isinstance(node.func.value, ast.Name) and node.func.value.id == "exit_done"]
    returning = _hscan_returning_handlers(handlers, source)
    known = {handler["locator"] for handler in handlers}
    problems = []
    for locator, spec in registry.items():
        if locator not in known:
            problems.append(f"{locator} 不是產品中的 handler")
        elif locator not in returning:
            problems.append(f"{locator} 不是返回型 handler（本體沒有 return）")
        if not isinstance(spec.get("reason"), str) or not spec["reason"].strip():
            problems.append(f"{locator} 缺少理由")
        if not isinstance(spec.get("stop_inclusive"), bool):
            problems.append(f"{locator} 缺少 stop_inclusive")
        if not spec.get("stop_calls") and not spec.get("exit_done"):
            problems.append(f"{locator} 缺少停止點形狀")
        for name in spec.get("stop_calls", ()):
            definitions = [node for node in functions if node.name == name]
            if len(definitions) != 1:
                problems.append(f"{locator} 的停止呼叫 {name} 在產品中定義 {len(definitions)} 次，必須恰好一次")
            if not any(call.func.id == name for call in calls):
                problems.append(f"{locator} 的停止呼叫 {name} 在產品中沒有呼叫點")
        if spec.get("exit_done") and not exit_done_adds:
            problems.append(f"{locator} 的停止形狀 exit_done.add 在產品中不存在")
        own = locator[0].split(".")[-1]
        if not any(call.func.id == own for call in calls):
            problems.append(f"{locator} 所在函式 {own} 在產品中沒有呼叫點")
    problems.extend(f"{locator} 是返回型 handler 卻未登錄" for locator in sorted(returning - set(registry)))
    return problems


def _hscan_caller_audit(handlers, source=None):
    """稽核：每個返回型 handler 的呼叫點（所在函式、行、原文）。回傳 {locator: [(呼叫端 qualname 尾名, 行, 原文)]}。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8") if source is None else source
    tree = ast.parse(source)
    lines = source.splitlines()
    rows = {}
    for locator in sorted(_hscan_returning_handlers(handlers, source)):
        own = locator[0].split(".")[-1]
        sites = []
        for function in _hscan_function_nodes(tree):
            for node in _hscan_statements(function):
                for expr in _hscan_statement_exprs(node):
                    if any(isinstance(sub, ast.Call) and isinstance(sub.func, ast.Name) and sub.func.id == own
                           for sub in ast.walk(expr)):
                        sites.append((function.name, node.lineno, lines[node.lineno - 1].strip()))
        rows[locator] = sorted(set(sites), key=lambda site: site[1])
    return rows


# 已知限制五（2026-12-06 編排者裁決，依 OD-112；擁有者可推翻）：驅動迴圈最外層的回邊與離開點。
# 驅動 handler 把第一個中斷登記後，延後處理視窗內再到達的第二個中斷若落在 `while True:` 標頭（回邊）、迴圈本體的
# `try:`，或迴圈自己的 `break`，這些行都在 try 保護之外（或 handler 已被 CPython 拆掉），第二個中斷直接逸出 run_ab：
# 重拋的是第二個物件（不變式 2），SECURED 之後也沒有報告（不變式 8）。產品結構不改（裁決採 A）。
# 登錄表綁定驅動 handler 的定位（必須同時在 _HSCAN_DEFERRED），行集合一律由 AST 求得，不寫行號。
# 豁免只在「延後處理 handler 的雙注入格，且第二次注入的鍵落在行集合」時適用，只豁免 exempt 列的不變式；
# 其餘不變式照驗，另加正向斷言（見 _hscan_l5_positive_problems）。單注入掃描與其他 handler 一律不適用。
_KNOWN_LIMIT_FIVE = {
    ("run_ab", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)", 1): {
        "reason": "第二個中斷落在驅動迴圈的回邊、迴圈本體 try 的標頭或迴圈自己的 break：不在任何 try 保護內，直接逸出",
        "exempt": ("2", "8"),
    },
}


def _hscan_l5_shape_problems(registry, handlers, source=None):
    """已知限制五登錄表的形狀核對：登錄的 handler 必須同時是延後處理 handler；其迴圈是 `while True`，本體恰好
    一個 Try（沒有 else／finally），該 Try 有且只有一個 `except BaseException` handler、本體是單一登記敘述，
    迴圈自己至少有一個 break；附非空理由與合法的豁免不變式。形狀不符就回報（不得默默擴大豁免）。"""
    by_locator = {handler["locator"]: handler for handler in handlers}
    shape = _hscan_single_statement_handlers(handlers)
    problems = []
    for locator, spec in registry.items():
        if not isinstance(spec.get("reason"), str) or not spec["reason"].strip():
            problems.append(f"{locator} 缺少理由")
        if not spec.get("exempt") or not set(spec["exempt"]) <= {"2", "8"}:
            problems.append(f"{locator} 的豁免不變式只能是 2、8")
        if locator not in _HSCAN_DEFERRED:
            problems.append(f"{locator} 不是延後處理 handler")
        handler = by_locator.get(locator)
        if handler is None or locator not in shape:
            problems.append(f"{locator} 不是產品中本體為單一登記敘述的 handler")
            continue
        _text, loop = _hscan_deferred_loop(handler, source)
        if loop is None:
            problems.append(f"{locator} 不在 while 迴圈內")
            continue
        if not (isinstance(loop.test, ast.Constant) and loop.test.value is True) or loop.orelse:
            problems.append(f"{locator} 的迴圈不是無 else 的 while True")
        if len(loop.body) != 1 or not isinstance(loop.body[0], ast.Try):
            problems.append(f"{locator} 的迴圈本體不是恰好一個 try（本體有 {len(loop.body)} 個敘述）")
            continue
        node = loop.body[0]
        if node.orelse or node.finalbody:
            problems.append(f"{locator} 的 try 有 else 或 finally")
        if len(node.handlers) != 1:
            problems.append(f"{locator} 的 try 不是恰好一個 except handler")
            continue
        clause = node.handlers[0]
        if not (isinstance(clause.type, ast.Name) and clause.type.id == "BaseException"):
            problems.append(f"{locator} 的 handler 不是 except BaseException")
        if len(clause.body) != 1 or (clause.body[0].lineno, clause.body[0].end_lineno) != handler["first"]:
            problems.append(f"{locator} 的 handler 本體不是登記敘述")
        if (node.body[0].lineno, node.body[-1].end_lineno) != handler["try"]:
            problems.append(f"{locator} 的 try 不是此 handler 保護的區段")
        if not _hscan_deferred_breaks(loop):
            problems.append(f"{locator} 的迴圈沒有 break")
    return problems


def _hscan_l5_line_set(loop):
    """已知限制五的行集合：迴圈的 While 標頭行、迴圈本體直接底下的 Try 行，加上迴圈自己的 break 行
    （不含巢狀迴圈與巢狀函式內的 break）。迴圈本體若多出別的敘述，它的行不在集合內，形狀核對另行報錯。"""
    if loop is None:
        return frozenset()
    lines = {loop.lineno}
    lines.update(node.lineno for node in loop.body if isinstance(node, ast.Try))
    lines.update(node.lineno for node in _hscan_deferred_breaks(loop))
    return frozenset(lines)


@functools.lru_cache(maxsize=8)
def _hscan_l5_lines_for(try_range, qualname):
    _text, loop = _hscan_deferred_loop({"try": try_range, "qualname": qualname})
    return _hscan_l5_line_set(loop)


def _hscan_l5_lines(handler):
    """handler 是已知限制五登錄的驅動 handler 時回傳行集合，否則空集合。"""
    if handler["locator"] not in _KNOWN_LIMIT_FIVE:
        return frozenset()
    return _hscan_l5_lines_for(handler["try"], handler["qualname"])


def _hscan_l5_applies(handler, key_s):
    """豁免適用條件：延後處理的驅動 handler、雙注入（有第二次注入的鍵）、鍵落在已知限制五的行集合。"""
    return (key_s is not None and handler["locator"] in _KNOWN_LIMIT_FIVE and handler["locator"] in _HSCAN_DEFERRED
            and key_s[0] == handler["qualname"] and key_s[1] in _hscan_l5_lines(handler))


def _hscan_l5_positive_problems(outcome, first, second, out_dir, renamed=False):
    """已知限制五的正向斷言：拋出的必須是第二個注入物件本身；磁碟上沒有 PASS 報告，有報告則必為非 PASS 且
    報告看得到中斷紀錄（exception 或 exception_backfill 事件）；不得正常返回。
    renamed：第一個中斷發生時報告已 rename 到位（已知限制二，例如共同出口報告迴圈的 `break`）。那份 PASS 報告
    早於兩個中斷，不是已知限制五造成的，與不變式 6 同一規則放行（與已知限制二重疊的格）；
    此時報告不要求有中斷紀錄，其餘斷言照舊。"""
    problems = []
    if "result" in outcome:
        problems.append("L5:正常返回")
    if outcome.get("raised") is not second:
        problems.append("L5:拋出的不是第二個注入物件")
    path = out_dir / "ab-report.json"
    if path.is_file():
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except Exception:  # noqa: BLE001 - 不完整由不變式 5 回報；這裡只保證不留下可讀為 PASS 的內容
            report = None
        if report is not None:
            if report.get("verdict") == "PASS" and renamed:
                pass
            elif report.get("verdict") == "PASS":
                problems.append("L5:留下 PASS 報告")
            elif not any(event.get("kind") in {"exception", "exception_backfill"}
                         and event.get("exception_type") in {type(first).__name__, type(second).__name__}
                         for event in report.get("events", ())):
                problems.append("L5:報告沒有中斷紀錄")
    return problems


def _hscan_l5_judge(handler, key_s, outcome, found, first, second, out_dir, renamed=False):
    """已知限制五的判定：適用時只濾掉登錄表列出的不變式（2、8），再加上正向斷言；回傳 (違反, 被豁免的違反)。
    不適用時原樣回傳。"""
    if not _hscan_l5_applies(handler, key_s):
        return found, []
    exempt = tuple(f"{code}:" for code in _KNOWN_LIMIT_FIVE[handler["locator"]]["exempt"])
    exempted = [item for item in found if item.startswith(exempt)]
    kept = [item for item in found if item not in exempted]
    return kept + _hscan_l5_positive_problems(outcome, first, second, out_dir, renamed), exempted


def _hscan_deferred_problems(registry, handlers, source=None):
    """R18-03：延後處理登錄表的 AST 核對：handler 本體是單一登記敘述；起點（`if caught:`）是迴圈 try 本體的第一個
    敘述且唯一；每個終點敘述在迴圈內恰好一個；迴圈至少有一個 break；附非空理由。"""
    shape = _hscan_single_statement_handlers(handlers)
    by_locator = {handler["locator"]: handler for handler in handlers}
    problems = []
    for locator, spec in registry.items():
        handler = by_locator.get(locator)
        if handler is None or locator not in shape:
            problems.append(f"{locator} 的本體不是單一登記敘述")
            continue
        if not isinstance(spec.get("reason"), str) or not spec["reason"].strip():
            problems.append(f"{locator} 缺少理由")
        text, loop = _hscan_deferred_loop(handler, source)
        if loop is None:
            problems.append(f"{locator} 不在 while 迴圈內")
            continue
        starts = [node for node in ast.walk(loop) if isinstance(node, ast.If)
                  and ast.get_source_segment(text, node.test) == "caught"]
        if len(starts) != 1 or starts[0].lineno != handler["try"][0]:
            problems.append(f"{locator} 的起點 {spec['start_text']} 不是 try 本體的第一個敘述或不唯一")
        for end_text in spec["end_texts"]:
            hits = [node for node in ast.walk(loop) if isinstance(node, ast.Expr)
                    and ast.get_source_segment(text, node) == end_text]
            if len(hits) != 1:
                problems.append(f"{locator} 的終點 {end_text} 命中 {len(hits)} 次")
        if not _hscan_deferred_breaks(loop):
            problems.append(f"{locator} 的迴圈沒有 break")
    return problems


def _hscan_single_statement_handlers(handlers):
    """AST 形狀：本體恰好一個敘述、且該敘述是 `_record_interrupt(...)` 的 handler。"""
    return {handler["locator"] for handler in handlers
            if handler["first"] == handler["body"] and handler["text"].startswith("_record_interrupt(")}


def _hscan_no_window_problems(registry, handlers, deferred=None):
    """A-31：無視窗登錄表與 AST 形狀必須一致：登錄的 handler 都符合形狀且附理由；符合形狀的都已登錄
    （R18-03：延後處理的 handler 改列 _HSCAN_DEFERRED，不得同時登錄為無視窗）。"""
    deferred = _HSCAN_DEFERRED if deferred is None else deferred
    shape = _hscan_single_statement_handlers(handlers)
    problems = [f"{locator} 的本體不是單一登記敘述" for locator in registry if locator not in shape]
    problems.extend(f"{locator} 同時登錄為無視窗與延後處理" for locator in registry if locator in deferred)
    problems.extend(f"{locator} 缺少理由" for locator, reason in registry.items()
                    if not isinstance(reason, str) or not reason.strip())
    problems.extend(f"{locator} 符合單一登記敘述的形狀卻未登錄"
                    for locator in sorted(shape - set(registry) - set(deferred)))
    return problems


def _hscan_unreachable_problems(registry, handlers):
    """A-31：不可達登錄表的 AST 核對：每列的 locator 必須是產品中真實存在的 handler，且附非空理由。"""
    known = {handler["locator"] for handler in handlers}
    problems = []
    for locator, reason in registry.items():
        if locator not in known:
            problems.append(f"{locator} 不是產品中的 handler")
        if not isinstance(reason, str) or not reason.strip():
            problems.append(f"{locator} 缺少理由")
    return problems


_HSCAN_FIXED = 6


def _hscan_fixed_handlers():
    handlers = _baseexception_handlers()
    driver = [item for item in handlers if item["qualname"] == "run_ab"]
    g_first = [item for item in handlers if item["locator"] in _HSCAN_G_FIRST]
    others = [item for item in handlers if item["qualname"] != "run_ab"
              and item["locator"] not in _HSCAN_G_FIRST
              and item["locator"] not in _HSCAN_UNREACHABLE]
    return driver + g_first + random.Random("handler-scan-1203").sample(
        others, _HSCAN_FIXED - len(driver) - len(g_first),
    )


@_settrace_only
def test_r12b_handler_scan_fixed_subset(tmp_path, monkeypatch):
    """雙注入 handler 固定子集：驅動迴圈與兩個 G 先行可達 handler 必選，其餘以固定種子抽樣。"""
    chosen = _hscan_fixed_handlers()
    details = []
    coverage, violations, cells = _hscan(tmp_path, monkeypatch, chosen, s_per_handler=2, details=details)
    assert all(scenario is not None for _locator, scenario, _size in coverage), coverage
    assert cells >= 6
    # A-31：每個被選的 handler 都有非空的 S 視窗，且實際注入數等於分母。
    assert _hscan_coverage_violations(chosen, details, _HSCAN_UNREACHABLE, _HSCAN_NO_WINDOW) == []
    assert violations == []


# R18-01：S 先到的雙注入裡，S 先到時入口不可達的 handler 登錄表（附理由）；以實際記錄核對沒有命中。目前為空。
_HSCAN_S_UNREACHABLE = {}


@_settrace_only
def test_r18_01_handler_scan_s_first_fixed_subset(tmp_path, monkeypatch):
    """R18-01：S 先到的雙注入固定子集（同一組 handler、每 handler 2 格）。入口與視窗以 S 先到的記錄另行求得，
    第二個中斷為 K；每個 handler 都要有 S 先到的可達入口與非空視窗，且實際注入數等於分母。"""
    chosen = _hscan_fixed_handlers()
    details = []
    coverage, violations, cells = _hscan(tmp_path, monkeypatch, chosen, s_per_handler=2, details=details, first="S")
    assert all(scenario is not None for _locator, scenario, _size in coverage), coverage
    assert all(row["first"] == "S" for row in details)
    assert cells >= 6
    assert _hscan_coverage_violations(chosen, details, _HSCAN_S_UNREACHABLE, _HSCAN_NO_WINDOW) == []
    assert violations == []


@_settrace_only
@pytest.mark.skipif(os.environ.get(_SCAN_FULL_ENV) != "1", reason=f"全量掃描需設定 {_SCAN_FULL_ENV}=1")
def test_r12b_handler_scan_full(tmp_path, monkeypatch):
    """雙注入 handler 全量掃描所有 BaseException handler；目前 30 個都必須可涵蓋。"""
    all_handlers = _baseexception_handlers()
    # 已知限制五的登錄表形狀必須與產品一致，才可使用弱化判定。
    assert _hscan_l5_shape_problems(_KNOWN_LIMIT_FIVE, all_handlers) == []
    # R17-V1／R18-01：SERIALWRAP_AB_FULL_HSCAN_SHARD=i/n 以（handler 索引，第一個中斷種類）單位序列的
    # 索引 % n == i 分片，讓多個行程並行；分片時涵蓋斷言只對該分片的單位檢查。
    shard = _hscan_parse_shard(os.environ.get("SERIALWRAP_AB_FULL_HSCAN_SHARD"))
    # R17-V1：全 PASS 情境的每個入口都注入完整視窗（SERIALWRAP_AB_FULL_HSCAN_PASS_WINDOW=sampled 可還原為抽樣）。
    pass_full = os.environ.get("SERIALWRAP_AB_FULL_HSCAN_PASS_WINDOW", "full") != "sampled"
    started = time.perf_counter()
    details = []
    # R18-01：分片單位是（handler 索引，第一個中斷種類）；K、S 先到各自求入口與視窗。
    units = _hscan_shard_units(all_handlers, shard)
    # 入口分母預設以「情境、行」計（每個可達入口各自記錄視窗並注入）；第一個入口注入完整視窗，其餘入口每個
    # 抽 S_PER_ENTRY 格。環境變數可放寬：ENTRIES=keys 改以含 scope 的鍵計；S_PER_ENTRY=all 全視窗。
    by_line = os.environ.get("SERIALWRAP_AB_FULL_HSCAN_ENTRIES", "lines") != "keys"
    per_entry = os.environ.get("SERIALWRAP_AB_FULL_HSCAN_S_PER_ENTRY", "2")
    coverage, violations, cells = [], [], 0
    for first in _HSCAN_FIRSTS:
        group = [handler for handler, unit_first in units if unit_first == first]
        if not group:
            continue
        part_coverage, part_violations, part_cells = _hscan(
            tmp_path / f"first-{first}", monkeypatch, group, all_entries=True, details=details, by_line=by_line,
            pass_full_window=pass_full, s_per_extra_entry=None if per_entry == "all" else int(per_entry),
            first=first)
        coverage += [(*item, first) for item in part_coverage]
        violations += part_violations
        cells += part_cells
    elapsed = round(time.perf_counter() - started, 1)
    # A-20：每個 handler 的入口分母（候選數、入口數、視窗大小、實際注入數）。
    denominators = [{"locator": row["locator"], "first": row["first"], "candidates": row["candidates"],
                     "entries": len(row["entries"]),
                     "window_total": sum(entry["window"] for entry in row["entries"]),
                     "injected": sum(entry["injected"] for entry in row["entries"]),
                     "l5_exempt_cells": row.get("l5_exempt_cells", 0)} for row in details]
    out = os.environ.get("SERIALWRAP_AB_FULL_SCAN_OUT")
    if out:
        with open(out, "a", encoding="utf-8") as handle:
            handle.write(json.dumps({"handler_scan": True, "shard": f"{shard[0]}/{shard[1]}", "handlers": len({handler["locator"] for handler, _first in units}),
                                     "units": [(handler["locator"], first) for handler, first in units],
                                     "cells": cells,
                                     "seconds": elapsed, "coverage": coverage, "denominators": denominators,
                                     "violations": violations},
                                    ensure_ascii=False, default=str) + "\n")
    for first, unreachable in (("K", _HSCAN_UNREACHABLE), ("S", _HSCAN_S_UNREACHABLE)):
        group = [handler for handler, unit_first in units if unit_first == first]
        rows = [row for row in details if row["first"] == first]
        uncovered = {locator for locator, scenario, _size, row_first in coverage
                     if scenario is None and row_first == first}
        assert uncovered == set(unreachable) & {handler["locator"] for handler in group}, first
        if not unreachable:
            assert len([item for item in coverage if item[3] == first]) == len(group)
        assert _hscan_coverage_violations(group, rows, unreachable, _HSCAN_NO_WINDOW) == [], first
    assert violations == []


# ---- 第 13 輪：位元組碼安全網、SECURED 出口、依賴上限與掃描器反向敏感度 -------------------------------


_MONITORING_ONLY = pytest.mark.skipif(
    sys.version_info < (3, 12) or not hasattr(sys, "monitoring"),
    reason="需要 sys.monitoring（Python 3.12+）",
)


def _instruction_report_check(outcome, out_dir, injected_types):
    assert "result" not in outcome
    assert isinstance(outcome.get("raised"), BaseException)
    report_path = out_dir / "ab-report.json"
    if report_path.is_file():
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert report["verdict"] != "PASS"
        assert any(event["kind"] in {"exception", "exception_backfill"}
                   and event["exception_type"] in injected_types for event in report["events"]), report["events"]


@_MONITORING_ONLY
def test_r13_01a_known_limit_four_diff_return_before_progress_save(tmp_path, monkeypatch):
    """已知限制四（2026-12-04 裁決）：同一敘述內的位元組碼時窗；只驗安全網。"""
    from tools.stage3 import ab_diff

    with monkeypatch.context() as patch:
        env, flags, _calls, captured = _scan_prepare(tmp_path, patch, "comparison-safety-fail")
        original = ab_diff.diff_l15

        def observe_return(*args, **kwargs):
            value = original(*args, **kwargs)
            flags["diff_returned_safety_fail"] = bool(value.get("safety_violations"))
            return value

        patch.setattr(ab_diff, "diff_l15", observe_return)
        injected = KeyboardInterrupt("R13-01-a K")
        probe = {"hit": False}
        outcome = {}

        def instruction(code, _offset, *_args):
            rounds = captured["state"].rounds if "state" in captured else []
            if (code.co_filename == _AB_RUNNER_CODE_FILE and code.co_qualname.endswith(".compare_l15")
                    and flags.get("diff_returned_safety_fail") and rounds and rounds[0].diff is None):
                probe["hit"] = True
                raise injected

        try:
            code = _nested_code(ab_runner._compare_round.__code__, ".compare_l15")
            outcome["result"] = _monitor_instructions(lambda: _run(tmp_path, env), instruction, [code])
        except BaseException as exc:  # noqa: BLE001 - 驗證非一般例外出口
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        assert probe["hit"], "探針未落在 diff 已返回、progress.diff 未保存的時窗"
        _instruction_report_check(outcome, tmp_path / "out", {"KeyboardInterrupt"})


@_MONITORING_ONLY
def test_r13_01b_known_limit_four_cleanup_flag_before_dependency_entry(tmp_path, monkeypatch):
    """已知限制四（2026-12-04 裁決）：同一敘述內的位元組碼時窗；只驗安全網。"""
    from tools.stage3 import dut_state

    with monkeypatch.context() as patch:
        env, flags, _calls, captured = _scan_prepare(tmp_path, patch, "all-pass")
        dependency_cleanup = dut_state.cleanup_instance
        flags["cleanup_dependency_entered"] = set()

        def mark_cleanup(instance, *args, **kwargs):
            flags["cleanup_dependency_entered"].add(id(instance))
            return dependency_cleanup(instance, *args, **kwargs)

        patch.setattr(dut_state, "cleanup_instance", mark_cleanup)
        injected = KeyboardInterrupt("R13-01-b K")
        probe = {"hit": False}
        outcome = {}

        def instruction(code, _offset, *_args):
            if code.co_filename != _AB_RUNNER_CODE_FILE or not code.co_qualname.endswith(".cleanup_instance"):
                return
            states = captured.get("state")
            if states is None:
                return
            pending = any(progress.cleanup_entered and progress.instance is not None
                          and id(progress.instance) not in flags["cleanup_dependency_entered"]
                          for progress in states.sides.values())
            if pending:
                probe["hit"] = True
                raise injected

        try:
            code = _nested_code(ab_runner._run_side.__code__, ".cleanup_instance")
            outcome["result"] = _monitor_instructions(lambda: _run(tmp_path, env), instruction, [code])
        except BaseException as exc:  # noqa: BLE001 - 驗證非一般例外出口
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        assert probe["hit"], "探針未落在 cleanup 旗標已存、依賴尚未進入的時窗"
        _instruction_report_check(outcome, tmp_path / "out", {"KeyboardInterrupt"})


@_MONITORING_ONLY
def test_r13_02_known_limit_four_interrupt_record_append_before_return(tmp_path, monkeypatch):
    """已知限制四（2026-12-04 裁決）：同一敘述內的位元組碼時窗；只驗安全網。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    key = next(key for key in record.keys
               if key[0] == "run_ab" and _line_text(key[1]) == 'phase = "main"')
    with monkeypatch.context() as patch:
        env, flags, _calls, captured = _scan_prepare(tmp_path / "case", patch, "all-pass")
        first = KeyboardInterrupt("R13-02 K")
        second = SystemExit(13)
        scan = _LineScan(key, first)
        outcome = {}

        def instruction(code, _offset, *_args):
            if code.co_filename != _AB_RUNNER_CODE_FILE or code.co_qualname != "_EventJournal.record_interrupt":
                return
            journal = captured["state"].journal if "state" in captured else None
            if journal is not None and any(item[0] is first for item in journal.interrupts or ()):
                flags["interrupt_appended_before_return"] = True
                raise second

        try:
            outcome["result"] = _monitor_instructions(
                lambda: scan.run(lambda: _run(tmp_path / "case", env)), instruction,
                [ab_runner._EventJournal.record_interrupt.__code__],
            )
        except BaseException as exc:  # noqa: BLE001 - 此時可能由第二個例外離開
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        assert scan.injected, "第一個 K 未送入驅動迴圈"
        assert flags.get("interrupt_appended_before_return"), "未觀察到 K 已 append、record_interrupt 尚未返回"
        _instruction_report_check(outcome, tmp_path / "case" / "out", {"KeyboardInterrupt", "SystemExit"})


@_settrace_only
def test_r13_03_every_secure_to_main_line_injection_has_report_attempt(tmp_path, monkeypatch):
    """R13-03：secure_output 返回後、phase 切換前各可執行行注入 K，SECURED 後必須進共同出口。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    targets = [key for key in record.keys if key[0] == "run_ab" and _line_text(key[1]) == 'phase = "main"']
    assert len(targets) == 1, targets
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path / "case", patch, "all-pass")
        injected = KeyboardInterrupt("R13-03 transition K")
        scan = _LineScan(targets[0], injected, output_dir=tmp_path / "case" / "out")

        def on_inject():
            flags["secured_at_injection"] = _scan_secured_at_injection(scan)

        scan.on_inject = on_inject
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path / "case", env))
        except BaseException as exc:  # noqa: BLE001 - 驗證重拋原物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        assert scan.injected
        assert outcome.get("raised") is injected
        report_path = tmp_path / "case" / "out" / "ab-report.json"
        assert report_path.is_file()
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert report["verdict"] != "PASS"
        assert flags["report_attempts"]
        assert any(event["kind"] in {"exception", "exception_backfill"}
                   and event["exception_type"] == "KeyboardInterrupt" for event in report["events"])
        assert _scan_violations(outcome, injected, flags, calls, captured, tmp_path / "case" / "out") == []


@_settrace_only
def test_r13_04_inventory_result_prevents_second_external_call(tmp_path, monkeypatch):
    """R13-04：列冊完成、舊完成標記尚未寫入時注入 K，重入不得再次呼叫列冊。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    targets = [key for key in record.keys if key[0].endswith(".common_exit")
               and _line_text(key[1]) == 'exit_done.add("inventory_call")']
    assert len(targets) == 1, targets
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path / "case", patch, "all-pass")
        original_inventory = ab_runner._output_files
        inventory_calls = {"count": 0, "first_result": None}

        def inventory_once(*args, **kwargs):
            inventory_calls["count"] += 1
            if inventory_calls["count"] > 1:
                raise OSError("second inventory call must not happen")
            value = original_inventory(*args, **kwargs)
            inventory_calls["first_result"] = value
            return value

        patch.setattr(ab_runner, "_output_files", inventory_once)
        injected = KeyboardInterrupt("R13-04 inventory K")
        scan = _LineScan(targets[0], injected)
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path / "case", env))
        except BaseException as exc:  # noqa: BLE001 - 驗證重拋原物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        assert scan.injected
        assert outcome.get("raised") is injected
        assert inventory_calls["count"] == 1
        report = json.loads((tmp_path / "case" / "out" / "ab-report.json").read_text(encoding="utf-8"))
        assert report["verdict"] == "ABORTED"
        assert report["files"] == inventory_calls["first_result"][0]


# A-24：外部模組的 callable 只能以「被呼叫」或登錄的位置出現。
# 非依賴登錄：型別、例外與資料類別；全部位置（註記、isinstance、except、建構）都不是外部副作用依賴。
_EXTERNAL_NON_DEPENDENCY_NAMES = {
    "proc.Runner": "型別別名（Callable 註記），只出現在註記位置，不是被呼叫的依賴。",
    "proc.Spawner": "型別別名（Callable 註記），只出現在註記位置，不是被呼叫的依賴。",
    "ab_manifest.AbManifest": "已載入 manifest 的資料型別，只用於註記與型別判斷。",
    "ab_manifest.AbSide": "manifest 的側別資料型別，只用於註記。",
    "reason_codes.HarnessError": "例外類別，只在 raise／except 位置；建構只組裝 code 與 detail，不讀寫外部狀態。",
    "release_check.PreStopSnapshot": "快照資料型別，只用於註記。",
    "release_check.ReleaseProbe": "Protocol 型別，只用於註記；實際探針呼叫經 verify_released 計為 side.probe。",
    "release_check.ReleaseResult": "釋放結果資料型別；建構只組裝欄位值。",
    "suites.SuiteRun": "suite 結果資料型別，只用於註記與型別判斷。",
    "suites.REPORT_ENDPOINTS": "常數（報告端點檔名），不是 callable；只組成路徑。",
    "ab_manifest.FrozenTree": "凍結樹資料型別，只出現在 isinstance 型別判斷。",
}
# 傳給本地函式的外部 callable：(本地函式, 位置引數索引) -> 理由；被傳的 callable 仍須在依賴上限表中有項目。
_EXTERNAL_PASS_SITES = {
    ("tree_stages", 1): "tree_stages 把 callable 交給 _call_dependency，計入 side.post_bundle_tree／side.post_runtime_tree。",
}
# 只讀取外部 callable 的 code 物件而不呼叫它：(函式名, 外部名稱) -> 理由；第二個引數必須是常數 "__code__"。
# 第 20 輪 D1：cleanup 的「已進入外部」以外部被呼叫者的 frame 是否出現在例外的 traceback 判定，
# 需要被呼叫者的 code 物件（以呼叫當下的模組屬性為準，測試替身也適用）。
_EXTERNAL_REFERENCE_SITES = {
    ("getattr", "dut_state.cleanup_instance"):
        "只讀 `__code__` 供 traceback 比對（stage_cleanup 的 may_call_cleanup），不呼叫；實際呼叫仍只有區域包裝內的一處並計入 side.cleanup。",
}
# 傳給本地函式的 callback 參數：(本地函式, 位置引數索引) -> 理由。
_CALLBACK_PASS_TARGETS = {
    ("_timestamp", 0): "_timestamp 只在 run.started_at／run.finished_at／side.started_at／side.finished_at 的依賴範圍內呼叫該來源。",
}
# 預設參數登錄：(函式 qualname, 參數名, 外部 callable) -> 實際使用它的依賴上限表接點。
_EXTERNAL_DEFAULT_CALLABLES = {
    ("run_ab", "run", "proc.run_cmd"): (
        "run.tool_revision", "run.verify_frozen", "side.verify_frozen", "side.verify_clean", "side.suite",
    ),
    ("run_ab", "spawn", "proc.spawn"): ("side.suite",),
    ("run_ab", "clock", "time.monotonic"): ("side.verify_clean", "side.snapshot", "side.verify_released", "side.suite"),
    ("run_ab", "sleep", "time.sleep"): ("side.verify_clean", "side.verify_released"),
    ("run_ab", "now", "jsonio.utc_now_iso"): (
        "run.started_at", "run.finished_at", "side.started_at", "side.finished_at", "side.suite",
    ),
}
_DEPENDENCY_CALLER_NAMES = frozenset({"_call_dependency", "dependency", "call"})
_EXTERNAL_STDLIB_MODULES = frozenset({"time"})


def _external_callable_violations(tree, source):
    """回傳 [(行號, 外部名稱, 原因)]：外部模組 callable 出現在未登錄的位置，或 callback 以未登錄方式傳遞。"""
    model = _PurityModel(tree, source)
    modules, members = {}, {}
    for node in tree.body:
        if isinstance(node, ast.ImportFrom) and node.module:
            if node.module == "tools.stage3":
                for alias in node.names:
                    modules[alias.asname or alias.name] = alias.name
            elif node.module.startswith("tools.stage3."):
                for alias in node.names:
                    members[alias.asname or alias.name] = f"{node.module.rsplit('.', 1)[-1]}.{alias.name}"
        elif isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name in _EXTERNAL_STDLIB_MODULES:
                    modules[alias.asname or alias.name] = alias.name

    def canonical(node):
        parts = []
        while isinstance(node, ast.Attribute):
            parts.append(node.attr)
            node = node.value
        if not isinstance(node, ast.Name):
            return None
        scope, records = model.lookup(node.id, node)
        if scope is not model.tree or len(records) != 1 or records[0]["kind"] != "import":
            return None
        parts.reverse()
        if node.id in modules and parts:
            return ".".join([modules[node.id], *parts])
        if node.id in members:
            return ".".join([members[node.id], *parts])
        return None

    def in_annotation(node):
        child, parent = node, model.parents.get(node)
        while parent is not None:
            if isinstance(parent, ast.arg) and parent.annotation is child:
                return True
            if isinstance(parent, (ast.FunctionDef, ast.AsyncFunctionDef)) and parent.returns is child:
                return True
            if isinstance(parent, ast.AnnAssign) and parent.annotation is child:
                return True
            child, parent = parent, model.parents.get(parent)
        return False

    violations = []
    for node in ast.walk(tree):
        if not isinstance(node, (ast.Name, ast.Attribute)) or not isinstance(node.ctx, ast.Load):
            continue
        parent = model.parents.get(node)
        if isinstance(parent, ast.Attribute) and parent.value is node:
            continue
        name = canonical(node)
        if name is None or isinstance(model.parents.get(node), (ast.Import, ast.ImportFrom)):
            continue
        if in_annotation(node) or name in _EXTERNAL_NON_DEPENDENCY_NAMES:
            continue
        is_call_position = isinstance(parent, ast.Call) and parent.func is node
        is_member_alias = name in set(members.values())
        if is_call_position:
            if is_member_alias or name not in _EXTERNAL_CALL_SITE_POINTS:
                violations.append((node.lineno, name, "from-import 的函式或未登錄的呼叫不會被依賴包裝計數"))
            continue
        if (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name)
                and parent.func.id in _DEPENDENCY_CALLER_NAMES and len(parent.args) > 2 and parent.args[2] is node):
            if is_member_alias or name not in _EXTERNAL_CALL_SITE_POINTS:
                violations.append((node.lineno, name, "傳給依賴呼叫的 callable 沒有依賴表項目"))
            continue
        if (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name) and node in parent.args
                and (parent.func.id, parent.args.index(node)) in _EXTERNAL_PASS_SITES
                and name in _EXTERNAL_CALL_SITE_POINTS and not is_member_alias):
            continue
        if (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name) and len(parent.args) >= 2
                and parent.args[0] is node and (parent.func.id, name) in _EXTERNAL_REFERENCE_SITES
                and isinstance(parent.args[1], ast.Constant) and parent.args[1].value == "__code__"
                and name in _EXTERNAL_CALL_SITE_POINTS):
            continue
        if isinstance(parent, ast.arguments):
            function = model.parents.get(parent)
            if isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
                arguments = [*function.args.posonlyargs, *function.args.args, *function.args.kwonlyargs]
                defaults = [*[None] * (len(function.args.posonlyargs) + len(function.args.args)
                                        - len(function.args.defaults)), *function.args.defaults,
                            *function.args.kw_defaults]
                parameter = next((arg.arg for arg, default in zip(arguments, defaults) if default is node), None)
                if (function.name, parameter, name) in _EXTERNAL_DEFAULT_CALLABLES:
                    continue
        violations.append((node.lineno, name, "外部 callable 出現在未登錄的非呼叫位置"))

    # 以預設參數綁定外部 callable 的參數：只能以同名關鍵字或依賴呼叫的位置引數傳遞。
    callbacks = {}
    for function in model.functions:
        arguments = [*function.args.posonlyargs, *function.args.args]
        defaults = [*[None] * (len(arguments) - len(function.args.defaults)), *function.args.defaults]
        pairs = [*zip(arguments, defaults), *zip(function.args.kwonlyargs, function.args.kw_defaults)]
        for arg, default in pairs:
            if default is not None and canonical(default) is not None:
                callbacks[(function, arg.arg)] = canonical(default)
    for node in ast.walk(tree):
        if not (isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load)):
            continue
        scope, records = model.lookup(node.id, node)
        if len(records) != 1 or records[0]["kind"] != "param" or (records[0]["function"], node.id) not in callbacks:
            continue
        parent = model.parents.get(node)
        if isinstance(parent, ast.keyword) and parent.arg == node.id:
            continue
        if (isinstance(parent, ast.Dict) and node in parent.values
                and isinstance(parent.keys[parent.values.index(node)], ast.Constant)
                and parent.keys[parent.values.index(node)].value == node.id):
            continue
        if (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name)
                and parent.func.id in _DEPENDENCY_CALLER_NAMES and node in parent.args and parent.args.index(node) >= 3):
            continue
        if (isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name) and node in parent.args
                and (parent.func.id, parent.args.index(node)) in _CALLBACK_PASS_TARGETS):
            continue
        violations.append((node.lineno, node.id, "外部 callable 參數以未登錄的方式傳遞或直接呼叫"))
    return violations


def test_r13_09_dependency_limit_table_covers_code_and_scanner_calls(tmp_path, monkeypatch):
    """I9 表涵蓋包裝呼叫、模組直接呼叫及傳入的 callable／probe，並以入口包裝實際計數。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    source_points = set()
    external_references = set()
    passed_callbacks = set()
    callback_argument_names = {"run", "spawn", "probe", "clock", "sleep", "now"}

    def dotted(node):
        if isinstance(node, ast.Name):
            return node.id
        if isinstance(node, ast.Attribute):
            prefix = dotted(node.value)
            return f"{prefix}.{node.attr}" if prefix else ""
        return ""

    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        function_name = dotted(node.func)
        if function_name.split(".", 1)[0] in {
            "suites", "dut_state", "ab_diff", "ab_verdict", "release_check", "ab_manifest", "reason_codes", "jsonio",
        }:
            external_references.add(function_name)
            for keyword in node.keywords:
                if keyword.arg in callback_argument_names and isinstance(keyword.value, ast.Name):
                    passed_callbacks.add((function_name, keyword.arg))
                if keyword.arg == "kwargs" and isinstance(keyword.value, ast.Dict):
                    for key, value in zip(keyword.value.keys, keyword.value.values):
                        if (isinstance(key, ast.Constant) and key.value in callback_argument_names
                                and isinstance(value, ast.Name)):
                            passed_callbacks.add((function_name, key.value))
        if isinstance(node.func, ast.Name) and node.func.id in {"_call_dependency", "call", "dependency"}:
            function_arg = node.args[2] if node.func.id == "_call_dependency" and len(node.args) > 2 else (
                node.args[2] if node.func.id in {"call", "dependency"} and len(node.args) > 2 else None
            )
            if function_arg is not None and dotted(function_arg).split(".", 1)[0] in {
                "suites", "dut_state", "ab_diff", "ab_verdict", "release_check", "ab_manifest", "reason_codes", "jsonio",
            }:
                external_references.add(dotted(function_arg))
                function_name = dotted(function_arg)
                for keyword in node.keywords:
                    if keyword.arg == "kwargs" and isinstance(keyword.value, ast.Dict):
                        for key, value in zip(keyword.value.keys, keyword.value.values):
                            if (isinstance(key, ast.Constant) and key.value in callback_argument_names
                                    and isinstance(value, ast.Name)):
                                passed_callbacks.add((function_name, key.value))
        if isinstance(node.func, ast.Name) and node.func.id == "_call_dependency" and len(node.args) >= 2:
            point_arg = node.args[1]
        elif isinstance(node.func, ast.Name) and node.func.id in {"call", "dependency"} and node.args:
            point_arg = node.args[0]
        else:
            continue
        if isinstance(point_arg, ast.Constant) and isinstance(point_arg.value, str):
            source_points.add(point_arg.value)
    source_points.update(_SCANNER_GENERATED_DEPENDENCY_POINTS)
    assert source_points <= set(_DEPENDENCY_CALL_LIMITS)
    assert external_references <= set(_EXTERNAL_CALL_SITE_POINTS), external_references - set(_EXTERNAL_CALL_SITE_POINTS)
    assert passed_callbacks <= set(_PASSED_CALLABLE_ARGUMENT_POINTS), \
        passed_callbacks - set(_PASSED_CALLABLE_ARGUMENT_POINTS)
    assert set(_PASSED_CALLABLE_ARGUMENT_POINTS) <= passed_callbacks, \
        set(_PASSED_CALLABLE_ARGUMENT_POINTS) - passed_callbacks
    mapped_points = ({point for points in _EXTERNAL_CALL_SITE_POINTS.values() for point in points}
                     | {point for points in _PASSED_CALLABLE_ARGUMENT_POINTS.values() for point in points})
    assert mapped_points <= set(_DEPENDENCY_CALL_LIMITS)
    assert set(_DEPENDENCY_CALL_LIMITS) <= source_points | mapped_points
    with monkeypatch.context() as patch:
        env, flags, _calls, _captured = _scan_prepare(tmp_path, patch, "side-product-fail")
        _run(tmp_path, env)
        invoked = {call[0] for call in flags["dependency_calls"]}
        assert invoked <= set(_DEPENDENCY_CALL_LIMITS)
        assert "side.probe" in invoked, "未觀察到傳入 verify_released／suite 的 probe 方法呼叫"
        assert _dependency_limit_violations(flags) == [], _dependency_limit_violations(flags)


def test_r14_02_dependency_limit_rows_have_over_limit_negative_samples():
    """上限表每列都以固定、超限一筆的樣本直接守住判斷器；改寬任一列會使本格失敗。"""
    assert _DEPENDENCY_CALL_LIMITS
    for point, rule in _DEPENDENCY_CALL_LIMITS.items():
        round_number, side_label, attempt, count, *argument = rule["negative"]
        flags = {"dependency_calls": [
            (point, round_number, side_label, attempt, *argument) for _ in range(count)
        ], "release_poll_limit": count - 1}
        violations = _dependency_limit_violations(flags)
        assert any(item[0] == point for item in violations), (point, rule, violations)


def _scan_invariant_sample_violations(tmp_path, invariant):
    """第 invariant 條不變式的獨立違反樣本，回傳 _scan_violations 的結果。"""
    injected = KeyboardInterrupt("reverse sensitivity")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "report_attempts": {1}, "dependency_calls": []}
    calls = []
    captured = {}
    outcome = {"raised": injected}
    out_dir = tmp_path / f"out-{invariant}"
    out_dir.mkdir()
    if invariant == 1:
        outcome["result"] = SimpleNamespace(verdict="ABORTED")
    elif invariant == 2:
        outcome["raised"] = SystemExit(7)
    elif invariant == 3:
        flags["fail_at_injection"] = True
        (out_dir / "ab-report.json").write_text(
            json.dumps(_scan_report_sample(verdict="INFRA_ERROR")), encoding="utf-8",
        )
    elif invariant == 4:
        key = ("safety", "token", 1, "r1-B/report")
        events = [
            {"seq": 1, "point": "p", "kind": "finding", "verdict": "FAIL", "_source_key": key},
            {"seq": 2, "point": "p", "kind": "finding_backfill", "verdict": "FAIL", "_source_key": key},
        ]
        calls = [(events[0], "p", "finding", None, key),
                 (events[1], "p", "finding_backfill", None, key)]
        captured["state"] = SimpleNamespace(journal=SimpleNamespace(events=events))
    elif invariant == 5:
        (out_dir / "ab-report.json").write_text("{incomplete", encoding="utf-8")
    elif invariant == 6:
        flags["renamed_at_injection"] = False
        (out_dir / "ab-report.json").write_text(
            json.dumps(_scan_report_sample(verdict="PASS")), encoding="utf-8",
        )
    elif invariant == 7:
        flags["instances"] = [object()]
    elif invariant == 8:
        flags["secured_at_injection"] = True
        flags["report_attempts"] = {1}
    elif invariant == 9:
        flags["dependency_calls"] = [("run.output_inventory", None, None, 1),
                                     ("run.output_inventory", None, None, 1)]
    elif invariant == 10:
        flags["saved_return_violations"] = [{
            "point": "run.output_inventory", "round": None, "side": None, "attempt": 1,
            "kind": "value", "verdict": "INFRA_ERROR", "reason_code": "HARNESS_SUITE_INFRA_ERROR",
            "content_kind": "inventory", "content": {"files": ()},
        }]
        (out_dir / "ab-report.json").write_text(
            json.dumps(_scan_report_sample(events=[])), encoding="utf-8",
        )
    return _scan_violations(outcome, injected, flags, calls, captured, out_dir)


@pytest.mark.parametrize("invariant", range(1, 11))
def test_r13_07_scan_violations_is_sensitive_to_each_invariant(tmp_path, invariant):
    """每條全域掃描不變式都有獨立違反樣本，確保掃描器刪除任一檢查都會被差分選集抓到。"""
    violations = _scan_invariant_sample_violations(tmp_path, invariant)
    assert any(item.startswith(f"{invariant}:") for item in violations), violations


def test_r16_i9_scan_lower_bound_has_independent_negative_sample(tmp_path):
    """I9 的補做下限只用未補做樣本驗證，不與呼叫上限違規共用。"""
    injected = KeyboardInterrupt("missing retry")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "report_attempts": {1}, "dependency_calls": [],
             "return_attempts": [("side.cleanup", 1, "A", 1, True, False)]}
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir)
    assert "9:未補做 side.cleanup attempt=2" in violations, violations


_ALLOWED_SIDE_EFFECT_CHAINING = {
    ("run_ab", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)"):
        "R13-02；已知限制四；2026-12-04 編排者裁決維持不拆，與分號同行屬同一種規避手法，允許清單只有此處。",
}
_C_SINGLE_PURE = "唯讀或純值呼叫，敘述只有一個狀態變更"
_C_R12_04 = "依賴返回值在同一敘述投影後保存（R12-04）"
_STATE_PRIMITIVE_CALLS = frozenset({
    "_emit_exception", "_emit_candidate", "_emit_observation", "_record_interrupt",
    "_register_product_failure", "_register_safety_finding", "guard",
})
# R18-04（協調者裁定）：不符合「唯一的不純呼叫是依賴呼叫、值節點就是該呼叫」的既有單一狀態變更敘述。
# 逐列登錄（owner qualname＋正規化後原文 → (類別, 理由)），只有原文完全相符才豁免；AST 核對見
# `_single_state_registry_problems`。列數固定斷言，新增列必須改 test_r18_04 的數字。
_SINGLE_STATE_CHANGE_REGISTRY = {
    ("run_ab.<locals>.main_flow", "base_env = dict(os.environ)"):
        (_C_SINGLE_PURE, "複製環境變數字典，只讀；純度無法自動證明（os.environ 迭代）"),
    ("run_ab.<locals>.inventory", 'inventory_outcome["value"] = _output_files(output, state.notes, required_paths=required)'):
        (_C_SINGLE_PURE, "列冊走訪回傳清單，入冊由 record_inventory 負責；_output_files 另會把診斷追加到 run notes；列冊依賴補做會重跑它，重複的診斷由報告端 `_build_report` 的 `_unique` 去重（不同來源的文字各帶來源，不會被併掉），不影響 verdict、事件與 files"),
    ("run_ab.<locals>.finish_timestamp", 'finished["primary_value"] = _timestamp(now)'):
        (_C_SINGLE_PURE, "時間字串格式化，時鐘失敗已在 _timestamp 內處理；只保存一個值"),
    ("run_ab.<locals>.secure_output", "output = requested.resolve()"):
        (_C_SINGLE_PURE, "路徑解析只讀檔案系統，不入冊"),
    ("_run_side.<locals>.dependency", 'progress.release_error = f"{point} failed: {_exception_label(value)}"'):
        (_C_SINGLE_PURE, "格式化型別名稱與受控碼字串（_exception_label 為純值函式）後保存一個欄位"),
    ("_jsonable", "projected[str(key)] = _jsonable(item)"):
        (_C_SINGLE_PURE, "遞迴投影純值到區域字典，不碰 run state"),
    ("run_ab.<locals>.secure_output",
     'output_secured = ( stat.S_ISDIR(secured.st_mode) and not stat.S_ISLNK(secured.st_mode) and '
     'allocated.st_dev == secured.st_dev and allocated.st_ino == secured.st_ino and (os.name != "posix" or ( '
     'secured.st_uid == os.geteuid() and stat.S_IMODE(secured.st_mode) == 0o700 )) )'):
        (_C_SINGLE_PURE, "A-09 的證明敘述：觀察點是它的 STORE 指令，拆開會改變證明觀察；呼叫只讀 stat 結果與 euid"),
    ("_run_side.<locals>.finish_owned.<locals>.stage_release_result", "progress.release = _failed_release()"):
        (_C_SINGLE_PURE, "建立固定的失敗釋放結果值，不入冊"),
    ("_run_side.<locals>.finish_owned.<locals>.abandon_release_result", "progress.release = _failed_release()"):
        (_C_SINGLE_PURE, "建立固定的失敗釋放結果值，不入冊"),
    ("_run_side.<locals>.finish_owned.<locals>.stage_cleanup.<locals>.cleanup_instance",
     "progress.cleanup_returned = [_text(item) for item in dut_state.cleanup_instance(instance)]"):
        (_C_R12_04, "依賴 cleanup_instance 返回後同一敘述投影成字串清單並保存（R12-04）；依賴只呼叫一次"),
    ("_run_side.<locals>.finish_owned.<locals>.stage_cleanup", "progress.cleanup_failure = _exception_label(cleanup_value)"):
        (_C_SINGLE_PURE, "格式化型別名稱與受控碼後保存一個欄位"),
}


def _single_state_registry_problems(registry, tree, source):
    """登錄表的 AST 核對：每列在產品中恰好出現一次；敘述是單一 Assign、恰一個狀態位置、其餘目標為區域名稱、
    沒有海象；值內不得直接呼叫入冊或狀態原語，也不得對 state／progress 做方法呼叫或使用 journal。"""
    model = _PurityModel(tree, source, module_loader=_purity_module_loader)
    found = {}
    for statement in (node for node in ast.walk(tree) if isinstance(node, ast.stmt)):
        key = (model.qualname_of(statement), " ".join((ast.get_source_segment(source, statement) or "").split()))
        if key in registry:
            found.setdefault(key, []).append(statement)
    problems = []
    for key, (category, reason) in registry.items():
        hits = found.get(key, [])
        if len(hits) != 1:
            problems.append(f"{key[0]}: {key[1][:40]} 命中 {len(hits)} 次")
            continue
        if category not in {_C_SINGLE_PURE, _C_R12_04} or not str(reason).strip():
            problems.append(f"{key[0]}: 類別或理由無效")
        statement = hits[0]
        nodes = list(_statement_nodes(statement))
        stores = [node for node in nodes if isinstance(node, (ast.Attribute, ast.Subscript, ast.Name))
                  and isinstance(node.ctx, (ast.Store, ast.Del))
                  and (not isinstance(node, ast.Name) or isinstance(statement, ast.Assign) and any(
                      node is target for target in statement.targets) and node.id in {
                      name for sub in model.own_nodes(model.enclosing_function(statement).body)
                      if isinstance(sub, (ast.Global, ast.Nonlocal)) for name in sub.names})]
        if not (isinstance(statement, ast.Assign) and len(stores) == 1
                and any(stores[0] is target for target in statement.targets)
                and all(isinstance(target, ast.Name) or target is stores[0] for target in statement.targets)
                and not any(isinstance(node, ast.NamedExpr) for node in nodes)):
            problems.append(f"{key[0]}: {key[1][:40]} 不是單一 Assign／恰一個狀態位置")
        for node in ast.walk(statement.value):
            if isinstance(node, ast.Call):
                name = _dotted(node.func)
                parts = name.split(".")
                if (parts[-1] in _STATE_PRIMITIVE_CALLS or "journal" in parts
                        or (len(parts) > 1 and parts[0] in {"state", "progress"})):
                    problems.append(f"{key[0]}: 值內含入冊或狀態原語 {name}")
    return problems


_PURE_CALL_REASONS = {
    "abs": "builtin 數值絕對值，不改變輸入。",
    "all": "builtin 只讀迭代值並回傳布林結果。",
    "any": "builtin 只讀迭代值並回傳布林結果。",
    "bool": "builtin 型別轉換，不改變輸入。",
    "bytes": "builtin 建立不可變位元組值，不改變來源。",
    "ContextVar": "建立模組內事件 scope 的 ContextVar，不讀寫目前 scope。",
    "dict": "builtin 建立區域字典投影，不改變來源。",
    "dict.fromkeys": "builtin 建立新字典，不改變來源 iterable。",
    "enumerate": "builtin 建立區域列舉 iterator，不改變來源。",
    "float": "builtin 數值轉換，不改變輸入。",
    "int": "builtin 數值轉換，不改變輸入。",
    "isinstance": "builtin 型別判斷，不改變輸入。",
    "issubclass": "builtin 型別判斷，不改變輸入。",
    "iter": "builtin 對 T6 內部清單／字典建立 iterator，不改變容器。",
    "len": "builtin 讀取長度，不改變容器。",
    "list": "builtin 建立區域清單投影，不改變來源 iterable。",
    "map": "builtin 建立惰性轉換 iterator；T6 使用處只傳入純轉換函式。",
    "max": "builtin 讀取 iterable 並選出最大值，不改變輸入。",
    "min": "builtin 讀取 iterable 並選出最小值，不改變輸入。",
    "range": "builtin 建立不可變數值序列 iterator。",
    "repr": "builtin 對 T6 內部值產生表示字串，不改變輸入。",
    "round": "builtin 數值轉換，不改變輸入。",
    "set": "builtin 建立區域集合投影，不改變來源 iterable。",
    "sorted": "builtin 建立排序後的新清單，不改變輸入；T6 key 函式均為純投影。",
    "str": "builtin 對 T6 已受控值產生字串投影，不改變容器。",
    "sum": "builtin 讀取數值 iterable 並回傳總和，不改變輸入。",
    "tuple": "builtin 建立不可變 tuple 投影，不改變來源 iterable。",
    "type": "builtin 讀取物件型別，不改變輸入。",
    "object": "builtin 建立新的空值物件，不讀寫既有狀態。",
    "zip": "builtin 建立區域配對 iterator，不改變來源。",
    "getattr": "只讀取 T6 Runner／結果物件的協定欄位。",
    "stat.S_ISDIR": "stat 模式位元判斷，不改變檔案系統。",
    "stat.S_ISLNK": "stat 模式位元判斷，不改變檔案系統。",
    "stat.S_IMODE": "stat 權限位元投影，不改變檔案系統。",
    "Path": "pathlib.Path 建立詞法路徑值，不讀寫檔案系統。",
    "SideResult": "T6 dataclass 值建構，只建立回傳物件。",
    "RoundResult": "T6 dataclass 值建構，只建立回傳物件。",
    "AbRunResult": "T6 dataclass 值建構，只建立回傳物件。",
    "hashlib.sha256": "建立區域雜湊器，不讀寫外部狀態。",
}
_PURE_METHOD_RECEIVER_REASONS = {
    ("get", receiver): reason for receiver, reason in {
        "_EVENT_CONTEXT": "ContextVar.get 只讀取目前事件 scope。",
        "chosen": "chosen 是本地判定 dict。",
        "diff": "diff 是已保存的比較結果 Mapping。",
        "event": "event 是 journal 事件 dict。",
        "exc.__dict__": "例外的 __dict__ 僅讀取受控 code 欄位。",
        "finished": "finished 是收尾時間狀態 dict。",
        "inventory_outcome": "inventory_outcome 是本地列冊狀態 dict。",
        "item": "item 是已保存的產品 finding dict。",
        "progress.post_tree_entered": "post_tree_entered 是本地狀態 dict。",
        "progress.post_tree_failure": "post_tree_failure 是本地狀態 dict。",
        "progress.post_tree_recorded": "post_tree_recorded 是本地狀態 dict。",
        "progress.post_tree_value": "post_tree_value 是本地狀態 dict。",
        "report_refs": "report_refs 是本地 report reference dict。",
        "row": "row 是已保存的 finding dict。",
        "manifest_doc": "manifest_doc 是由 side.manifest_doc 複製出的本地 dict。",
        "state.sides": "sides 是本地 SessionProgress dict。",
        "trees": "trees 是本地 tree digest dict。",
        "trees.get(label, {})": "get 回傳本地 tree digest dict。",
        "winner": "winner 是已保存的 reducer 決定 dict。",
    }.items()
}
_PURE_METHOD_RECEIVER_REASONS.update({
    ("items", "mapping_copy"): "mapping_copy 是 dict(value) 複製出的本地 dict，items 只讀欄位。",
    ("strip", "_text(getattr(result, 'stdout', ''))"): "接收者是 _text 投影產生的不可變字串。",
    ("strip", "line.partition(':')[2]"): "接收者是 partition 產生的不可變字串。",
    ("decode", "data"): "data 是已由 bytes 型別守衛限定的本地 bytes；decode 不修改來源。",
    ("partition", "line"): "line 是不可變字串。",
    ("partition", "source_token"): "source_token 是已由 str 型別守衛限定的本地字串。",
    ("lower", "progress.label"): "label 是不可變側別字串。",
    ("lower", "side_label"): "side_label 是不可變側別字串。",
    ("encode", "host_name"): "host_name 是不可變字串。",
    ("hexdigest", "hashlib.sha256(data)"): "接收者是區域雜湊器。",
    ("hexdigest", "hashlib.sha256(host_name.encode('utf-8'))"): "接收者是區域雜湊器。",
    ("relative_to", "Path(path)"): "Path.relative_to 僅做詞法路徑運算。",
    ("relative_to", "Path(report_dir)"): "Path.relative_to 僅做詞法路徑運算。",
    ("relative_to", "path"): "path 是 Path，relative_to 僅做詞法路徑運算。",
    ("relative_to", "resolved"): "resolved 是 Path，relative_to 僅做詞法路徑運算。",
    ("as_posix", "Path(path).relative_to(out_dir)"): "Path 的詞法分隔符投影。",
    ("as_posix", "Path(report_dir).relative_to(out_dir)"): "Path 的詞法分隔符投影。",
    ("as_posix", "path.relative_to(out_dir)"): "Path 的詞法分隔符投影。",
    ("splitlines", "Path('/proc/self/status').read_text(encoding='ascii')"):
        "read_text 的不可變字串結果；檔案 I/O 仍由 read_text 計為副作用。",
    ("join", "'; '"): "字串 join 建立新字串；輸入項只讀。",
    ("side_results", "state"): "state 是 _RunState，side_results 只投影已保存狀態。",
    ("public_events", "state.journal"): "journal 是 _EventJournal，public_events 只投影已保存事件。",
})
_MUTATING_METHOD_NAMES = {
    "add", "append", "clear", "extend", "insert", "pop", "remove", "setdefault", "update", "write",
}
_EXTERNAL_CALL_ROOTS = {
    "ab_diff", "ab_manifest", "ab_verdict", "dut_state", "jsonio", "reason_codes", "release_check", "suites",
}


_BUILTIN_NAMES = frozenset(dir(builtins))
_SCALAR_KINDS = frozenset({"str", "bytes", "int", "float", "bool", "path"})
_PLAIN_KINDS = frozenset({"dict", "list", "tuple", "set", "items", "str", "bytes", "int", "float", "bool", "path"})
_CONSUMING_BUILTINS = {
    "all": "first", "any": "first", "bytes": "first", "dict": "first", "dict.fromkeys": "first",
    "enumerate": "first", "filter": "rest", "frozenset": "first", "iter": "first", "list": "first",
    "map": "rest", "max": "minmax", "min": "minmax", "reversed": "first", "set": "first",
    "sorted": "first", "sum": "first", "tuple": "first", "zip": "all",
}
_CONSUMING_METHODS = {"join": "first"}
_RECEIVER_TYPE_KINDS = {
    "get": {"dict"}, "items": {"dict"}, "strip": {"str"}, "lower": {"str"}, "upper": {"str"},
    "partition": {"str"}, "splitlines": {"str"}, "encode": {"str"}, "join": {"str"},
    "decode": {"bytes"}, "hexdigest": {"hasher"}, "relative_to": {"path"}, "as_posix": {"path"},
}
_STR_RESULT_METHODS = {"strip", "lstrip", "rstrip", "lower", "upper", "replace", "format", "join",
                       "removeprefix", "removesuffix", "as_posix", "read_text", "hexdigest", "decode"}
_OPERATOR_DUNDERS = {
    ast.Add: ("__add__", "__radd__", "__iadd__"), ast.Sub: ("__sub__", "__rsub__", "__isub__"),
    ast.Mult: ("__mul__", "__rmul__", "__imul__"), ast.Div: ("__truediv__", "__rtruediv__", "__itruediv__"),
    ast.FloorDiv: ("__floordiv__", "__rfloordiv__", "__ifloordiv__"), ast.Mod: ("__mod__", "__rmod__", "__imod__"),
    ast.Pow: ("__pow__", "__rpow__", "__ipow__"), ast.MatMult: ("__matmul__", "__rmatmul__", "__imatmul__"),
    ast.BitOr: ("__or__", "__ror__", "__ior__"), ast.BitAnd: ("__and__", "__rand__", "__iand__"),
    ast.BitXor: ("__xor__", "__rxor__", "__ixor__"), ast.LShift: ("__lshift__", "__rlshift__", "__ilshift__"),
    ast.RShift: ("__rshift__", "__rrshift__", "__irshift__"),
    ast.USub: ("__neg__",), ast.UAdd: ("__pos__",), ast.Invert: ("__invert__",),
    ast.Eq: ("__eq__",), ast.NotEq: ("__ne__", "__eq__"), ast.Lt: ("__lt__", "__gt__"),
    ast.LtE: ("__le__", "__ge__"), ast.Gt: ("__gt__", "__lt__"), ast.GtE: ("__ge__", "__le__"),
    ast.In: ("__contains__", "__iter__", "__getitem__"), ast.NotIn: ("__contains__", "__iter__", "__getitem__"),
}
_TRUTH_DUNDERS = ("__bool__", "__len__")
_ATTRIBUTE_DUNDERS = ("__getattr__", "__getattribute__", "__get__")
_ALL_PROTOCOL_DUNDERS = frozenset(
    {name for names in _OPERATOR_DUNDERS.values() for name in names}
    | set(_TRUTH_DUNDERS) | set(_ATTRIBUTE_DUNDERS) | {"__getitem__", "__iter__", "__next__", "__call__", "__index__"}
)
_PROPERTY_DECORATORS = {"property", "cached_property", "functools.cached_property", "abc.abstractproperty"}
_CONSTRUCTION_HOOKS = {"__init__", "__new__", "__post_init__", "__init_subclass__", "__set_name__"}


def _definition_time_expressions(node):
    """巢狀 def 在定義時求值的運算式（A-05）：decorators、defaults、kw_defaults；annotations 因 PEP 563 不求值。"""
    return [*node.decorator_list, *node.args.defaults, *[d for d in node.args.kw_defaults if d is not None]]


def _dotted(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        prefix = _dotted(node.value)
        return f"{prefix}.{node.attr}" if prefix else ast.unparse(node)
    return ""


class _PurityModel:
    """單一模組的詞法綁定、型別證明與呼叫圖；純度只能由證明成立，無法證明一律視為有副作用。"""

    def __init__(self, tree, source, *, module_loader=None, label="<module>", _foreign_cache=None):
        self.tree, self.source, self.label = tree, source, label
        self.parents = {}
        for parent in ast.walk(tree):
            for child in ast.iter_child_nodes(parent):
                self.parents[child] = parent
        self.scopes = [tree]
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef,
                                 ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
                self.scopes.append(node)
        self.bindings = {scope: self._collect(scope) for scope in self.scopes}
        # (綁定所在作用域, 名稱)：被 global／nonlocal 在其他作用域重新綁定的名稱，不得當成單一綁定。
        self.rebound = set()
        for node in ast.walk(tree):
            if isinstance(node, (ast.Global, ast.Nonlocal)):
                for name in node.names:
                    scope = self.parent_scope(self.scope_of(node)) if isinstance(node, ast.Nonlocal) else self.tree
                    while scope is not None and name not in self.bindings[scope]:
                        scope = self.parent_scope(scope)
                    self.rebound.add((scope, name))
        self.functions = [node for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))]
        self.foreign = {}
        self._foreign_cache = {} if _foreign_cache is None else _foreign_cache
        self._load_foreign(module_loader)
        self._pure = None
        self._type_cache = {}
        self._ctor_cache = {}

    # ---------- 綁定 ----------
    def _collect(self, scope):
        records = {}
        statements = scope.body if isinstance(getattr(scope, "body", None), list) else []
        declared = {name for node in self.own_nodes(statements)
                    if isinstance(node, (ast.Global, ast.Nonlocal)) for name in node.names}

        def add(name, kind, node, **extra):
            if name not in declared:
                records.setdefault(name, []).append({"kind": kind, "node": node, **extra})

        if isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
            args = scope.args
            positional = [*args.posonlyargs, *args.args]
            defaults = [None] * (len(positional) - len(args.defaults)) + list(args.defaults)
            for index, (arg, default) in enumerate(zip(positional, defaults)):
                add(arg.arg, "param", arg, annotation=arg.annotation, default=default, index=index, function=scope)
            if args.vararg:
                add(args.vararg.arg, "param", args.vararg, annotation=None, default=None, index=None, function=scope)
            for arg, default in zip(args.kwonlyargs, args.kw_defaults):
                add(arg.arg, "param", arg, annotation=arg.annotation, default=default, index=None, function=scope)
            if args.kwarg:
                add(args.kwarg.arg, "param", args.kwarg, annotation=None, default=None, index=None, function=scope)
            body = [scope.body] if isinstance(scope, ast.Lambda) else scope.body
        elif isinstance(scope, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
            for generator in scope.generators:
                for sub in ast.walk(generator.target):
                    if isinstance(sub, ast.Name):
                        add(sub.id, "comp", sub, generator=generator, simple=sub is generator.target)
            body = []
        else:
            body = scope.body

        def visit(node):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                add(node.name, "def", node)
                for decorator in node.decorator_list:
                    visit(decorator)
                for default in [*node.args.defaults, *[d for d in node.args.kw_defaults if d is not None]]:
                    visit(default)
                return
            if isinstance(node, ast.ClassDef):
                add(node.name, "class", node)
                for item in [*node.decorator_list, *node.bases, *(k.value for k in node.keywords)]:
                    visit(item)
                return
            if isinstance(node, (ast.Lambda, ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
                if isinstance(node, ast.Lambda):
                    for default in [*node.args.defaults, *[d for d in node.args.kw_defaults if d is not None]]:
                        visit(default)
                else:
                    visit(node.generators[0].iter)
                return
            if isinstance(node, ast.Import):
                for alias in node.names:
                    add((alias.asname or alias.name).split(".")[0], "import", node, module=alias.name, member=None)
            elif isinstance(node, ast.ImportFrom):
                for alias in node.names:
                    add(alias.asname or alias.name, "import", node, module=node.module or "", member=alias.name,
                        level=node.level)
            elif isinstance(node, ast.Assign):
                for target in node.targets:
                    for sub in ast.walk(target):
                        if isinstance(sub, ast.Name) and isinstance(sub.ctx, ast.Store):
                            add(sub.id, "assign", node, value=node.value, simple=sub is target)
            elif isinstance(node, ast.AnnAssign):
                if isinstance(node.target, ast.Name):
                    add(node.target.id, "annassign", node, annotation=node.annotation, value=node.value)
            elif isinstance(node, ast.AugAssign):
                if isinstance(node.target, ast.Name):
                    add(node.target.id, "augassign", node)
            elif isinstance(node, (ast.For, ast.AsyncFor)):
                for sub in ast.walk(node.target):
                    if isinstance(sub, ast.Name):
                        add(sub.id, "for", sub, iter=node.iter, target=node.target, simple=sub is node.target)
            elif isinstance(node, ast.With) or isinstance(node, ast.AsyncWith):
                for item in node.items:
                    if item.optional_vars is not None:
                        for sub in ast.walk(item.optional_vars):
                            if isinstance(sub, ast.Name):
                                add(sub.id, "with", sub)
            elif isinstance(node, ast.ExceptHandler):
                if node.name:
                    add(node.name, "except", node)
            elif isinstance(node, ast.NamedExpr):
                add(node.target.id, "walrus", node, value=node.value)
            elif isinstance(node, ast.Delete):
                for target in node.targets:
                    for sub in ast.walk(target):
                        if isinstance(sub, ast.Name):
                            add(sub.id, "del", sub)
            elif isinstance(node, (ast.MatchAs, ast.MatchStar)):
                if node.name:
                    add(node.name, "match", node)
            for child in ast.iter_child_nodes(node):
                visit(child)

        for statement in body:
            visit(statement)
        return records

    def scope_of(self, node):
        child, parent = node, self.parents.get(node)
        skipped = set()
        while parent is not None:
            if isinstance(parent, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                if any(child is item for item in parent.body):
                    return parent
            elif isinstance(parent, ast.Lambda):
                if child is parent.body:
                    return parent
            elif isinstance(parent, ast.comprehension):
                grand = self.parents.get(parent)
                if parent.iter is child and grand.generators[0] is parent:
                    skipped.add(grand)
            elif isinstance(parent, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
                if parent not in skipped:
                    return parent
            child, parent = parent, self.parents.get(parent)
        return self.tree

    def parent_scope(self, scope):
        if scope is self.tree:
            return None
        return self.scope_of(scope)

    def lookup(self, name, node):
        scope, first = self.scope_of(node), True
        while scope is not None:
            if not (isinstance(scope, ast.ClassDef) and not first):
                records = self.bindings[scope].get(name)
                if records:
                    return scope, records
            first = False
            scope = self.parent_scope(scope)
        return None, []

    def enclosing_function(self, node):
        scope = self.scope_of(node)
        while scope is not None and not isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef)):
            scope = self.parent_scope(scope)
        return scope

    def enclosing_class(self, function):
        parent = self.scope_of(function)
        return parent if isinstance(parent, ast.ClassDef) else None

    def unshadowed(self, root, node):
        """白名單名稱只在確實解析到 builtins，或唯一的模組層 import／class 時成立。"""
        scope, records = self.lookup(root, node)
        if (scope, root) in self.rebound:
            return False
        if scope is None:
            return root in _BUILTIN_NAMES
        if root in _BUILTIN_NAMES:
            return False
        return scope is self.tree and len(records) == 1 and records[0]["kind"] in {"import", "class"}

    # ---------- 型別 ----------
    def annotation_type(self, annotation, at=None):
        if annotation is None:
            return None
        at = annotation if at is None else at
        if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
            try:
                inner = ast.parse(annotation.value, mode="eval").body
            except SyntaxError:
                return None
            return self.annotation_type(inner, at)
        if isinstance(annotation, ast.BinOp) and isinstance(annotation.op, ast.BitOr):
            left, right = annotation.left, annotation.right
            if isinstance(right, ast.Constant) and right.value is None:
                return self.annotation_type(left, at)
            if isinstance(left, ast.Constant) and left.value is None:
                return self.annotation_type(right, at)
            return None
        base, arguments = annotation, []
        if isinstance(annotation, ast.Subscript):
            base = annotation.value
            index = annotation.slice
            arguments = list(index.elts) if isinstance(index, ast.Tuple) else [index]
        if isinstance(base, ast.Name):
            name = base.id
            scope, records = self.lookup(name, at)
            if scope is None:
                simple = {"str": "str", "bytes": "bytes", "int": "int", "float": "float", "bool": "bool"}
                if name in simple and not arguments:
                    return (simple[name],)
                if name == "dict":
                    return ("dict", self.annotation_type(arguments[0], at) if len(arguments) > 0 else None,
                            self.annotation_type(arguments[1], at) if len(arguments) > 1 else None)
                if name in {"list", "set", "frozenset"}:
                    return ("list" if name == "list" else "set",
                            self.annotation_type(arguments[0], at) if arguments else None)
                if name == "tuple":
                    elements = {self.annotation_type(item, at) for item in arguments
                                if not (isinstance(item, ast.Constant) and item.value is Ellipsis)}
                    return ("tuple", elements.pop() if len(elements) == 1 else None)
                return None
            if len(records) != 1:
                return None
            record = records[0]
            if record["kind"] == "class" and scope is self.tree:
                return ("class", self, record["node"])
            if record["kind"] == "import":
                member = record.get("member")
                if record["module"] == "pathlib" and member == "Path":
                    return ("path",)
                if record["module"] == "contextvars" and member == "ContextVar":
                    return ("contextvar",)
                if record["module"] == "typing" and member == "Optional" and arguments:
                    return self.annotation_type(arguments[0], at)
                foreign = self.foreign.get(name)
                if foreign is not None and foreign[1] is not None:
                    return ("class", foreign[0], foreign[1])
            return None
        return None

    def class_field_type(self, cls_type, attribute):
        _kind, model, node = cls_type
        for item in node.body:
            if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name) and item.target.id == attribute:
                return model.annotation_type(item.annotation)
        for base in node.bases:
            base_type = model.annotation_type(base)
            if base_type is not None and base_type[0] == "class":
                found = self.class_field_type(base_type, attribute)
                if found is not None:
                    return found
        return None

    def class_method(self, cls_type, attribute):
        _kind, model, node = cls_type
        for item in node.body:
            if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name == attribute:
                return model, item
        for base in node.bases:
            base_type = model.annotation_type(base)
            if base_type is not None and base_type[0] == "class":
                found = self.class_method(base_type, attribute)
                if found is not None:
                    return found
        return None

    def type_of(self, expr, depth=0):
        key = id(expr)
        if key in self._type_cache:
            return self._type_cache[key]
        if depth > 8:
            return None
        self._type_cache[key] = None
        result = self._type_of(expr, depth + 1)
        self._type_cache[key] = result
        return result

    def _element(self, container):
        if container is None:
            return None
        if container[0] in {"list", "set", "tuple"}:
            return container[1]
        if container[0] == "dict":
            return container[1]
        if container[0] == "items":
            return ("tuple", None)
        if container[0] == "str":
            return ("str",)
        return None

    def _type_of(self, expr, depth):
        if isinstance(expr, ast.Constant):
            value = expr.value
            for kind, python in (("bool", bool), ("int", int), ("float", float), ("str", str), ("bytes", bytes)):
                if isinstance(value, python):
                    return (kind,)
            return None
        if isinstance(expr, ast.JoinedStr):
            return ("str",)
        if isinstance(expr, ast.ListComp):
            return ("list", self.type_of(expr.elt, depth))
        if isinstance(expr, ast.SetComp):
            return ("set", self.type_of(expr.elt, depth))
        if isinstance(expr, ast.List):
            return ("list", None)
        if isinstance(expr, ast.Tuple):
            return ("tuple", None)
        if isinstance(expr, ast.Set):
            return ("set", None)
        if isinstance(expr, (ast.Dict, ast.DictComp)):
            return ("dict", None, None)
        if isinstance(expr, ast.BinOp) and isinstance(expr.op, ast.Div):
            left = self.type_of(expr.left, depth)
            return ("path",) if left is not None and left[0] == "path" else None
        if isinstance(expr, ast.IfExp):
            left, right = self.type_of(expr.body, depth), self.type_of(expr.orelse, depth)
            return left if left == right else None
        if isinstance(expr, ast.BoolOp):
            kinds = {self.type_of(value, depth) for value in expr.values}
            return kinds.pop() if len(kinds) == 1 else None
        if isinstance(expr, ast.NamedExpr):
            return self.type_of(expr.value, depth)
        if isinstance(expr, ast.Name):
            return self._name_type(expr, depth)
        if isinstance(expr, ast.Attribute):
            return self._attribute_type(expr, depth)
        if isinstance(expr, ast.Subscript):
            base = self.type_of(expr.value, depth)
            if base is None:
                return None
            if base[0] in {"list", "str", "bytes", "tuple"} and isinstance(expr.slice, ast.Slice):
                return base
            if base[0] in {"list", "tuple"}:
                return base[1]
            if base[0] == "dict":
                return base[2]
            if base[0] == "str":
                return ("str",)
            return None
        if isinstance(expr, ast.Call):
            return self._call_type(expr, depth)
        return None

    def _name_type(self, expr, depth):
        scope, records = self.lookup(expr.id, expr)
        if scope is None or not records:
            return None
        declarations = [item for item in records if item["kind"] == "annassign"]
        if declarations:
            # 明確的型別宣告（參數以外的區域註記）決定名稱的型別；其餘綁定只准賦值或 for 目標，
            # 且已能證明型別者必須與宣告同一個種類（宣告不得與已證明的值相衝突）。
            declared = {self._record_type(item, depth) for item in declarations}
            if len(declared) != 1 or None in declared:
                return None
            kind = next(iter(declared))[0]
            for item in records:
                if item["kind"] not in {"annassign", "assign", "for"}:
                    return None
                if item["kind"] == "assign" and item["simple"]:
                    value_type = self.type_of(item["value"], depth)
                    if value_type is not None and value_type[0] != kind:
                        return None
            return next(iter(declared))
        if (scope, expr.id) in self.rebound:
            return None
        if len(records) != 1:
            # 多次綁定只有在每一次都證明為同一個型別時才算未被重綁成其他型別。
            if not all(item["kind"] in {"assign", "for", "param", "walrus"} for item in records):
                return None
            kinds = {self._record_type(item, depth) for item in records}
            return kinds.pop() if len(kinds) == 1 else None
        return self._record_type(records[0], depth)

    def _record_type(self, record, depth):
        kind = record["kind"]
        if kind == "param":
            function = record["function"]
            if record["index"] == 0 and isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
                owner = self.enclosing_class(function)
                decorators = {_dotted(item) for item in function.decorator_list}
                if owner is not None and not (decorators & {"staticmethod", "classmethod"}) and record["annotation"] is None:
                    return ("class", self, owner)
            return self.annotation_type(record["annotation"])
        if kind == "annassign":
            declared = self.annotation_type(record["annotation"])
            if declared is not None and record["value"] is not None:
                actual = self.type_of(record["value"], depth)
                if actual is not None and actual[0] != declared[0]:
                    return None
            return declared
        if kind in {"assign", "walrus"}:
            if kind == "assign" and not record["simple"]:
                return None
            return self.type_of(record["value"], depth)
        if kind in {"for", "comp"}:
            iterable = record["iter"] if kind == "for" else record["generator"].iter
            container = self.type_of(iterable, depth)
            if record["simple"]:
                return self._element(container)
            target = record["target"] if kind == "for" else record["generator"].target
            if container is not None and container[0] == "items" and isinstance(target, ast.Tuple) and len(target.elts) == 2:
                position = [item is record["node"] for item in target.elts]
                if any(position):
                    return container[1] if position[0] else container[2]
            return None
        return None

    def _attribute_type(self, expr, depth):
        if expr.attr == "__dict__":
            return ("dict", None, None)
        base = self.type_of(expr.value, depth)
        if base is None:
            return None
        if base[0] == "class":
            found = self.class_field_type(base, expr.attr)
            if found is not None:
                return found
            method = self.class_method(base, expr.attr)
            if method is not None and any(_dotted(item) in _PROPERTY_DECORATORS for item in method[1].decorator_list):
                return method[0].annotation_type(method[1].returns)
            return None
        if base[0] == "path" and expr.attr in {"parent"}:
            return ("path",)
        if base[0] == "path" and expr.attr in {"name", "suffix", "stem"}:
            return ("str",)
        return None

    def _call_type(self, expr, depth):
        func = expr.func
        if isinstance(func, ast.Name):
            scope, records = self.lookup(func.id, func)
            if scope is None:
                if func.id in {"str", "repr"}:
                    return ("str",)
                if func.id in {"int", "len"}:
                    return ("int",)
                if func.id == "bool":
                    return ("bool",)
                if func.id == "bytes":
                    return ("bytes",)
                if func.id in {"dict"}:
                    return ("dict", None, None)
                if func.id in {"min", "max"} and len(expr.args) == 1:
                    return self._element(self.type_of(expr.args[0], depth))
                if func.id in {"list", "sorted"}:
                    return ("list", self._element(self.type_of(expr.args[0], depth)) if expr.args else None)
                if func.id in {"tuple"}:
                    return ("tuple", self._element(self.type_of(expr.args[0], depth)) if expr.args else None)
                if func.id in {"set", "frozenset"}:
                    return ("set", self._element(self.type_of(expr.args[0], depth)) if expr.args else None)
                return None
            if len(records) == 1 and (scope, func.id) not in self.rebound:
                record = records[0]
                if record["kind"] == "class" and scope is self.tree:
                    return ("class", self, record["node"])
                if record["kind"] == "import" and record["module"] == "pathlib" and record.get("member") == "Path":
                    return ("path",)
                if record["kind"] == "import" and record["module"] == "contextvars":
                    return ("contextvar",)
                if record["kind"] == "import":
                    foreign = self.foreign.get(func.id)
                    if foreign is not None and foreign[1] is not None:
                        return ("class", foreign[0], foreign[1])
                if record["kind"] == "def":
                    return self.annotation_type(record["node"].returns, record["node"])
                if record["kind"] == "param" and func.id == "cls":
                    return None
            return None
        if isinstance(func, ast.Attribute):
            root = func.value
            if isinstance(root, ast.Name):
                scope, records = self.lookup(root.id, root)
                if scope is None and root.id == "dict" and func.attr == "fromkeys":
                    return ("dict", None, None)
                if (scope is self.tree and len(records) == 1 and records[0]["kind"] == "import"
                        and records[0]["module"] == "hashlib" and func.attr == "sha256"):
                    return ("hasher",)
                if scope is self.tree and len(records) == 1 and records[0]["kind"] == "class":
                    method = self.class_method(("class", self, records[0]["node"]), func.attr)
                    if method is not None:
                        return method[0].annotation_type(method[1].returns)
            if isinstance(root, ast.Name):
                foreign = self.foreign.get(root.id)
                scope, records = self.lookup(root.id, root)
                if (foreign is not None and foreign[1] is None and scope is self.tree
                        and len(records) == 1 and records[0]["kind"] == "import"):
                    function = next((item for item in foreign[0].tree.body
                                     if isinstance(item, ast.FunctionDef) and item.name == func.attr), None)
                    return foreign[0].annotation_type(function.returns) if function is not None else None
            base = self.type_of(root, depth)
            if base is None:
                return None
            leaf = func.attr
            if base[0] == "dict":
                if leaf == "get":
                    return base[2]
                if leaf == "items":
                    return ("items", base[1], base[2])
                if leaf == "keys":
                    return ("list", base[1])
                if leaf == "values":
                    return ("list", base[2])
                if leaf == "copy":
                    return base
                return None
            if base[0] == "str":
                if leaf in _STR_RESULT_METHODS:
                    return ("str",)
                if leaf == "partition":
                    return ("tuple", ("str",))
                if leaf in {"split", "splitlines"}:
                    return ("list", ("str",))
                if leaf == "encode":
                    return ("bytes",)
                return None
            if base[0] == "bytes" and leaf == "decode":
                return ("str",)
            if base[0] == "hasher" and leaf == "hexdigest":
                return ("str",)
            if base[0] == "path":
                if leaf in {"relative_to", "resolve", "with_suffix", "joinpath"}:
                    return ("path",)
                if leaf in _STR_RESULT_METHODS:
                    return ("str",)
                return None
            if base[0] == "class":
                method = self.class_method(base, leaf)
                if method is not None:
                    return method[0].annotation_type(method[1].returns)
        return None

    def kind_of(self, expr):
        found = self.type_of(expr)
        return found[0] if found else None

    # ---------- 外部模組 ----------
    def _load_foreign(self, module_loader):
        if module_loader is None:
            return
        for node in self.tree.body:
            if isinstance(node, ast.ImportFrom) and node.module and node.module.startswith("tools.stage3"):
                for alias in node.names:
                    local = alias.asname or alias.name
                    module_name = node.module if node.module != "tools.stage3" else f"tools.stage3.{alias.name}"
                    foreign_model = self._foreign_model(module_loader, module_name)
                    if foreign_model is None:
                        continue
                    if node.module == "tools.stage3":
                        self.foreign[local] = (foreign_model, None)
                    else:
                        cls = next((item for item in foreign_model.tree.body
                                    if isinstance(item, ast.ClassDef) and item.name == alias.name), None)
                        self.foreign[local] = (foreign_model, cls)

    def _foreign_model(self, module_loader, module_name):
        if module_name in self._foreign_cache:
            return self._foreign_cache[module_name]
        self._foreign_cache[module_name] = None
        loaded = module_loader(module_name)
        if loaded is None:
            return None
        foreign_tree, foreign_source = loaded
        model = _PurityModel(foreign_tree, foreign_source, label=module_name, _foreign_cache=self._foreign_cache)
        self._foreign_cache[module_name] = model
        return model

    def all_models(self):
        models = [self]
        for model in self._foreign_cache.values():
            if model is not None and model is not self and model not in models:
                models.append(model)
        return models

    def protocol_candidates(self):
        """產品與 import 進來的模組中，所有 property 與協定 dunder 的實作。"""
        properties, dunders = {}, {}
        for model in self.all_models():
            for cls in (node for node in ast.walk(model.tree) if isinstance(node, ast.ClassDef)):
                for item in cls.body:
                    if not isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        continue
                    if any(_dotted(decorator) in _PROPERTY_DECORATORS for decorator in item.decorator_list):
                        properties.setdefault(item.name, []).append((model, item))
                    elif item.name in _ALL_PROTOCOL_DUNDERS:
                        dunders.setdefault(item.name, []).append((model, item))
        return properties, dunders

    # ---------- 呼叫效果 ----------
    def own_nodes(self, body):
        """函式被呼叫時會執行的節點：本體，加上巢狀 def／class 在定義時求值的部分（defaults、decorators、類別本體）。"""

        def visit(node):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                yield node
                for item in _definition_time_expressions(node):
                    yield from visit(item)
                return
            if isinstance(node, ast.ClassDef):
                yield node
                for item in [*node.decorator_list, *node.bases, *(k.value for k in node.keywords)]:
                    yield from visit(item)
                for item in node.body:
                    yield from visit(item)
                return
            if isinstance(node, ast.Lambda):
                yield node
                for item in [*node.args.defaults, *[d for d in node.args.kw_defaults if d is not None]]:
                    yield from visit(item)
                return
            yield node
            for child in ast.iter_child_nodes(node):
                yield from visit(child)

        for statement in body:
            yield from visit(statement)

    def resolve_callee(self, call):
        func = call.func
        if isinstance(func, ast.Name):
            scope, records = self.lookup(func.id, func)
            if (scope, func.id) in self.rebound or len(records) != 1:
                return None
            record = records[0]
            if record["kind"] == "def":
                return ("def", self, record["node"])
            if record["kind"] == "class":
                return ("class", self, record["node"])
            if (record["kind"] == "param" and record["index"] == 0
                    and isinstance(record["function"], (ast.FunctionDef, ast.AsyncFunctionDef))
                    and any(_dotted(item) == "classmethod" for item in record["function"].decorator_list)):
                owner = self.enclosing_class(record["function"])
                return ("class", self, owner) if owner is not None else None
            return None
        if isinstance(func, ast.Attribute):
            base = func.value
            if isinstance(base, ast.Name):
                scope, records = self.lookup(base.id, base)
                if len(records) == 1 and (scope, base.id) not in self.rebound:
                    record = records[0]
                    owner = None
                    if record["kind"] == "class":
                        owner = ("class", self, record["node"])
                    elif (record["kind"] == "param" and record["index"] == 0
                          and isinstance(record["function"], (ast.FunctionDef, ast.AsyncFunctionDef))
                          and any(_dotted(item) == "classmethod" for item in record["function"].decorator_list)):
                        enclosing = self.enclosing_class(record["function"])
                        owner = ("class", self, enclosing) if enclosing is not None else None
                    if owner is not None:
                        method = self.class_method(owner, func.attr)
                        return ("def", method[0], method[1]) if method else None
            found = self.type_of(base)
            if found is not None and found[0] == "class":
                method = self.class_method(found, func.attr)
                if method is not None:
                    return ("def", method[0], method[1])
        return None

    def constructor_pure(self, cls_type):
        """A-08：建構時執行的程式（hook、decorator、metaclass、基底類別）無法證明純就視為有副作用。"""
        _kind, model, node = cls_type
        key = id(node)
        if key in self._ctor_cache:
            return self._ctor_cache[key]
        self._ctor_cache[key] = False
        result = model._constructor_pure(node)
        self._ctor_cache[key] = result
        return result

    def _constructor_pure(self, node):
        if node.keywords:
            return False
        for decorator in node.decorator_list:
            target = decorator.func if isinstance(decorator, ast.Call) else decorator
            if isinstance(target, ast.Name):
                scope, records = self.lookup(target.id, target)
                if not (scope is self.tree and len(records) == 1 and records[0]["kind"] == "import"
                        and records[0]["module"] == "dataclasses" and records[0].get("member") == "dataclass"):
                    return False
            else:
                return False
        for item in node.body:
            if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name in _CONSTRUCTION_HOOKS:
                return False
            if isinstance(item, (ast.AnnAssign, ast.Assign)):
                value = item.value
                for sub in ast.walk(value) if value is not None else ():
                    if isinstance(sub, ast.Call):
                        if not (isinstance(sub.func, ast.Name) and sub.func.id == "field"
                                and all(k.arg != "default_factory" or (isinstance(k.value, ast.Name)
                                                                       and k.value.id in {"list", "dict", "set"})
                                        for k in sub.keywords)):
                            return False
        for base in node.bases:
            if isinstance(base, ast.Name) and base.id == "object" and self.lookup("object", base)[0] is None:
                continue
            base_type = self.annotation_type(base)
            if base_type is None or base_type[0] != "class" or not self.constructor_pure(base_type):
                return False
        return True

    def receiver_effect(self, call):
        func = call.func
        found = self.type_of(func.value)
        if found is None:
            return ("impure", f"receiver of {func.attr} has no proven type")
        kind = found[0]
        if kind == "class":
            method = self.class_method(found, func.attr)
            if method is None:
                return ("impure", f"{func.attr} is not a method of the proven class")
            return ("edges", [method])
        if kind in _RECEIVER_TYPE_KINDS.get(func.attr, ()):
            return ("edges", [])
        if kind == "contextvar" and func.attr == "get":
            return ("edges", [])
        return ("impure", f"{func.attr} is not proven on receiver type {kind}")

    def iterable_proven(self, expr):
        if isinstance(expr, (ast.List, ast.Tuple, ast.Set, ast.Dict, ast.Constant, ast.JoinedStr)):
            return True
        if isinstance(expr, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
            return all(self.iterable_proven(generator.iter) for generator in expr.generators)
        if isinstance(expr, ast.BoolOp):
            return all(self.iterable_proven(value) for value in expr.values)
        if isinstance(expr, ast.IfExp):
            return self.iterable_proven(expr.body) and self.iterable_proven(expr.orelse)
        if isinstance(expr, ast.Call) and isinstance(expr.func, ast.Name) and expr.func.id == "range" \
                and self.lookup("range", expr.func)[0] is None:
            return True
        found = self.type_of(expr)
        return found is not None and found[0] in _PLAIN_KINDS

    def consumed_arguments(self, call, mode):
        positional = list(call.args)
        if mode == "first":
            if len(positional) > 1 and isinstance(call.func, ast.Name) and call.func.id == "iter":
                return None
            return positional[:1]
        if mode == "rest":
            return positional[1:]
        if mode == "all":
            return positional
        if mode == "minmax":
            return positional[:1] if len(positional) == 1 else []
        return positional

    def call_effect(self, call, whitelist, receivers, mutating, external_roots):
        func = call.func
        name = _dotted(func)
        leaf = func.attr if isinstance(func, ast.Attribute) else (func.id if isinstance(func, ast.Name) else name)
        root = name.split(".", 1)[0]
        if leaf in mutating or leaf.startswith("_emit_"):
            return ("impure", f"mutating call {leaf}")
        if leaf in {"_record_interrupt", "_call_dependency"} or root in external_roots:
            return ("impure", f"dependency call {name}")
        if isinstance(func, ast.Attribute):
            receiver = ast.unparse(func.value)
            if (leaf, receiver) in receivers:
                effect = self.receiver_effect(call)
                if effect[0] == "impure":
                    return effect
                mode = _CONSUMING_METHODS.get(leaf)
                if mode is not None:
                    arguments = self.consumed_arguments(call, mode)
                    if arguments is None or not all(self.iterable_proven(item) for item in arguments):
                        return ("impure", f"{leaf} consumes an unproven iterable")
                return effect
        if name == "asdict" and self._is_dataclasses_asdict(call):
            return self._asdict_effect(call)
        if name in whitelist and self.unshadowed(root, call):
            mode = _CONSUMING_BUILTINS.get(name)
            if mode is not None:
                arguments = self.consumed_arguments(call, mode)
                if arguments is None or not all(self.iterable_proven(item) for item in arguments):
                    return ("impure", f"{name} consumes an unproven iterable")
            resolved = self.resolve_callee(call)
            if resolved is not None and resolved[0] == "class" and not self.constructor_pure(resolved):
                return ("impure", f"constructor of {name} runs unproven code")
            return ("edges", [])
        resolved = self.resolve_callee(call)
        if resolved is None:
            return ("impure", f"unresolved call {name}")
        kind, model, node = resolved
        if kind == "class":
            if self.constructor_pure(resolved):
                return ("edges", [])
            return ("impure", f"constructor of {name} runs unproven code")
        return ("edges", [(model, node)])

    def _is_dataclasses_asdict(self, call):
        scope, records = self.lookup("asdict", call.func)
        return (scope is self.tree and len(records) == 1 and records[0]["kind"] == "import"
                and records[0]["module"] == "dataclasses" and records[0].get("member") == "asdict"
                and (scope, "asdict") not in self.rebound)

    def _plain_value_type(self, found, depth=0):
        if found is None or depth > 4:
            return False
        if found[0] in {"str", "int", "float", "bool", "bytes"}:
            return True
        if found[0] in {"list", "set", "tuple"}:
            return self._plain_value_type(found[1], depth + 1)
        if found[0] == "dict":
            return self._plain_value_type(found[1], depth + 1) and self._plain_value_type(found[2], depth + 1)
        return False

    def _asdict_effect(self, call):
        """asdict 只在引數已證明是欄位全為純值（字串、數值、純值容器）的 dataclass 實例時才視為純。"""
        if len(call.args) != 1 or call.keywords:
            return ("impure", "asdict arguments unproven")
        found = self.type_of(call.args[0])
        if found is None or found[0] != "class":
            return ("impure", "asdict argument has no proven dataclass type")
        _kind, model, node = found
        if not any(_dotted(item.func if isinstance(item, ast.Call) else item) in {"dataclass", "dataclasses.dataclass"}
                   for item in node.decorator_list):
            return ("impure", "asdict argument is not a dataclass")
        for item in node.body:
            if isinstance(item, ast.AnnAssign) and not self._plain_value_type(model.annotation_type(item.annotation)):
                return ("impure", "asdict dataclass has a non-plain field")
        return ("edges", [])

    # ---------- 隱式協定 ----------
    def protocols(self):
        if not hasattr(self, "_protocols"):
            self._protocols = self.protocol_candidates()
        return self._protocols

    def protocol_effect(self, names, operands):
        _properties, dunders = self.protocols()
        impls = [(model, fn) for name in names for model, fn in dunders.get(name, ())]
        if not impls:
            return ("edges", [])
        selected = []
        for operand in operands:
            found = self.type_of(operand)
            if found is not None and found[0] in _PLAIN_KINDS | {"contextvar", "hasher"}:
                continue
            if found is not None and found[0] == "class":
                for name in names:
                    method = self.class_method(found, name)
                    if method is not None:
                        selected.append(method)
                continue
            selected.extend(impls)
        return ("edges", selected)

    def implicit_effect(self, node):
        properties, dunders = self.protocols()
        if isinstance(node, ast.Attribute) and isinstance(node.ctx, ast.Load):
            found = self.type_of(node.value)
            edges = []
            candidates = properties.get(node.attr, ())
            if candidates:
                if found is not None and found[0] == "class":
                    method = self.class_method(found, node.attr)
                    if method is not None and any(_dotted(item) in _PROPERTY_DECORATORS
                                                  for item in method[1].decorator_list):
                        edges.append(method)
                elif found is None or found[0] not in _PLAIN_KINDS | {"contextvar", "hasher"}:
                    edges.extend(candidates)
            if any(dunders.get(name) for name in _ATTRIBUTE_DUNDERS):
                edges.extend(self.protocol_effect(_ATTRIBUTE_DUNDERS, [node.value])[1])
            return ("edges", edges) if edges else None
        names, operands = None, None
        if isinstance(node, ast.BinOp):
            names, operands = _OPERATOR_DUNDERS.get(type(node.op), ()), [node.left, node.right]
        elif isinstance(node, ast.AugAssign):
            names, operands = _OPERATOR_DUNDERS.get(type(node.op), ()), [node.target, node.value]
        elif isinstance(node, ast.UnaryOp):
            names = _TRUTH_DUNDERS if isinstance(node.op, ast.Not) else _OPERATOR_DUNDERS.get(type(node.op), ())
            operands = [node.operand]
        elif isinstance(node, ast.Compare):
            names = tuple(dict.fromkeys(name for op in node.ops for name in _OPERATOR_DUNDERS.get(type(op), ())))
            operands = [node.left, *node.comparators]
        elif isinstance(node, ast.BoolOp):
            names, operands = _TRUTH_DUNDERS, node.values
        elif isinstance(node, (ast.If, ast.While, ast.IfExp, ast.Assert)):
            names, operands = _TRUTH_DUNDERS, [node.test]
        elif isinstance(node, ast.Subscript) and isinstance(node.ctx, ast.Load):
            names, operands = ("__getitem__",), [node.value]
        elif isinstance(node, (ast.For, ast.AsyncFor)):
            names, operands = ("__iter__", "__next__"), [node.iter]
        elif isinstance(node, ast.comprehension):
            names, operands = ("__iter__", "__next__"), [node.iter]
        if not names:
            return None
        effect = self.protocol_effect(names, operands)
        return effect if effect[1] else None

    # ---------- 呼叫圖 ----------
    def effect_impure(self, effect, pure):
        if effect is None:
            return False
        if effect[0] == "impure":
            return True
        for model, function in effect[1]:
            if model is self:
                if function not in pure:
                    return True
            elif not model.function_is_pure(function):
                return True
        return False

    def function_is_pure(self, function, whitelist=None, receivers=None, mutating=None, external_roots=None):
        if self._pure is None:
            self.compute_pure(whitelist or {}, receivers or {}, mutating or set(), external_roots or set())
        return function in self._pure

    def compute_pure(self, whitelist, receivers, mutating, external_roots):
        self._config = (whitelist, receivers, mutating, external_roots)
        direct_impure, graph = set(), {}
        for function in self.functions:
            edges = set()
            nonlocal_names = {name for node in self.own_nodes(function.body)
                              if isinstance(node, (ast.Global, ast.Nonlocal)) for name in node.names}
            impure = False
            for node in self.own_nodes(function.body):
                if isinstance(node, (ast.Attribute, ast.Subscript)) and isinstance(node.ctx, (ast.Store, ast.Del)):
                    impure = True
                elif (isinstance(node, ast.Name) and isinstance(node.ctx, (ast.Store, ast.Del))
                      and node.id in nonlocal_names):
                    impure = True
                elif isinstance(node, ast.Call):
                    effect = self.call_effect(node, *self._config)
                    if effect[0] == "impure":
                        impure = True
                    else:
                        edges.update(item[1] for item in effect[1] if item[0] is self)
                        if any(item[0] is not self and not item[0].function_is_pure(
                                item[1], *self._config) for item in effect[1]):
                            impure = True
                else:
                    effect = self.implicit_effect(node)
                    if effect is not None:
                        edges.update(item[1] for item in effect[1] if item[0] is self)
                        if any(item[0] is not self and not item[0].function_is_pure(
                                item[1], *self._config) for item in effect[1]):
                            impure = True
            if impure:
                direct_impure.add(function)
            graph[function] = edges
        pure = set(self.functions) - direct_impure
        changed = True
        while changed:
            changed = False
            for function in tuple(pure):
                if any(target not in pure for target in graph[function]):
                    pure.remove(function)
                    changed = True
        self._pure = pure
        return pure


    # ---------- 守門 ----------
    def qualname_of(self, node):
        names = []
        scope = self.scope_of(node)
        while scope is not None and scope is not self.tree:
            if isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                names.append(scope.name)
            scope = self.parent_scope(scope)
        return ".<locals>.".join(reversed(names)) if names else None

    def receiver_failures(self, receivers):
        """A-04：表中每個 (方法, 接收者) 在產品的每個呼叫處都要有型別證明；回傳 [(項目, 行號, 原因)]。"""
        failures = []
        for node in ast.walk(self.tree):
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                entry = (node.func.attr, ast.unparse(node.func.value))
                if entry in receivers:
                    effect = self.receiver_effect(node)
                    if effect[0] == "impure":
                        failures.append((entry, node.lineno, effect[1]))
        return failures

    def is_dependency_call(self, call):
        """R18-04：呼叫的是 `_EXTERNAL_CALL_SITE_POINTS` 登錄的模組屬性，且模組名稱以詞法綁定解析到模組層 import。"""
        func = call.func
        if not (isinstance(func, ast.Attribute) and isinstance(func.value, ast.Name)):
            return False
        root = func.value.id
        if f"{root}.{func.attr}" not in _EXTERNAL_CALL_SITE_POINTS or not self.unshadowed(root, call):
            return False
        _scope, records = self.lookup(root, call.func)
        return len(records) == 1 and records[0]["kind"] == "import"

    def chaining_violations(self, whitelist, receivers, mutating, external_roots, allowed_table, registry=None):
        registry = _SINGLE_STATE_CHANGE_REGISTRY if registry is None else registry
        config = (whitelist, receivers, mutating, external_roots)
        pure = self.compute_pure(*config)
        declared = {}

        def declared_names(function):
            if function not in declared:
                declared[function] = {name for sub in self.own_nodes(function.body)
                                      if isinstance(sub, (ast.Global, ast.Nonlocal)) for name in sub.names}
            return declared[function]

        def call_impure(call):
            return self.effect_impure(self.call_effect(call, *config), pure)

        def is_state_store(node, statement):
            if isinstance(node, (ast.Attribute, ast.Subscript)) and isinstance(node.ctx, (ast.Store, ast.Del)):
                return True
            if isinstance(node, ast.Name) and isinstance(node.ctx, (ast.Store, ast.Del)):
                function = self.enclosing_function(statement)
                return True if function is None else node.id in declared_names(function)
            return False

        violations, allowed = [], []
        for statement in (node for node in ast.walk(self.tree) if isinstance(node, ast.stmt)):
            nodes = list(_statement_nodes(statement))
            impure_calls = [node for node in nodes if isinstance(node, ast.Call) and call_impure(node)]
            stores = [node for node in nodes if is_state_store(node, statement)]
            # 原子結果擷取：恰好一個狀態位置直接接收那一個依賴呼叫的返回值；其餘目標只能是區域名稱。
            # R18-04：唯一的不純呼叫必須是依賴呼叫（以名稱綁定解析的模組屬性），而且賦值的值節點就是該呼叫本身。
            single_store_shape = (
                isinstance(statement, ast.Assign) and len(stores) == 1
                and any(stores[0] is target for target in statement.targets)
                and all(isinstance(target, ast.Name) or target is stores[0] for target in statement.targets)
                and not any(isinstance(node, ast.NamedExpr) for node in nodes)
            )
            registered = (
                single_store_shape
                and (self.qualname_of(statement), " ".join((ast.get_source_segment(self.source, statement) or "").split()))
                in registry
            )
            atomic = single_store_shape and (registered or (
                len(impure_calls) == 1 and statement.value is impure_calls[0]
                and self.is_dependency_call(impure_calls[0])
            ))
            operations = []
            if atomic:
                operations.append("atomic result capture")
            for node in nodes:
                if atomic and (registered or node in impure_calls or node in stores):
                    # 豁免成立時仍做推導式倍數檢查（A-07）。
                    if (node in impure_calls or node in stores) and _comprehension_multiplicity(self, node, statement) > 1:
                        operations.append(f"{_dotted(node.func) if isinstance(node, ast.Call) else 'state store'} "
                                          "(repeated by comprehension)")
                    continue
                label = None
                if isinstance(node, ast.Call) and call_impure(node):
                    label = _dotted(node.func)
                elif isinstance(node, ast.NamedExpr):
                    label = "NamedExpr"
                elif is_state_store(node, statement):
                    label = "state store"
                elif self.effect_impure(self.implicit_effect(node), pure):
                    label = f"implicit {type(node).__name__}"
                if label is not None:
                    operations.append(label)
                    if _comprehension_multiplicity(self, node, statement) > 1:
                        operations.append(f"{label} (repeated by comprehension)")
            if len(operations) < 2:
                continue
            text = " ".join((ast.get_source_segment(self.source, statement) or "").split())
            owner = self.qualname_of(statement)
            key = (owner, text)
            if key in allowed_table:
                allowed.append((key, allowed_table[key]))
            else:
                violations.append((owner, statement.lineno, text, operations))
        return violations, allowed


def _statement_nodes(statement):
    def visit(node, *, root=False):
        if isinstance(node, ast.stmt) and not root:
            return
        yield node
        if isinstance(node, ast.Lambda):
            for default in [*node.args.defaults, *(value for value in node.args.kw_defaults if value is not None)]:
                yield from visit(default)
            return
        for child in ast.iter_child_nodes(node):
            yield from visit(child)

    yield from visit(statement, root=True)


def _within(model, node, ancestor):
    while node is not None:
        if node is ancestor:
            return True
        node = model.parents.get(node)
    return False


def _comprehension_multiplicity(model, node, statement):
    """A-07：推導式的元素、條件與第二層以後的 iterable 可能執行多次；第一層 iterable 只求值一次。"""
    child, parent = node, model.parents.get(node)
    while parent is not None and parent is not statement:
        if isinstance(parent, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
            if isinstance(child, ast.comprehension):
                if not (child is parent.generators[0] and _within(model, node, child.iter)):
                    return 2
            else:
                return 2
        child, parent = parent, model.parents.get(parent)
    return 1


def _purity_module_loader(module_name):
    """A-06：以 AST 讀取（不匯入、不修改）產品 import 進來的 tools/stage3 模組，供屬性與運算子協定分析。"""
    relative = module_name.rsplit(".", 1)[-1]
    base = Path(_AB_RUNNER_CODE_FILE).parent
    for candidate in (base / f"{relative}.py", base / relative / "__init__.py"):
        if candidate.is_file():
            module_source = candidate.read_text(encoding="utf-8")
            return ast.parse(module_source), module_source
    return None


def _side_effect_chaining_violations(tree, source):
    """逐敘述計算副作用；純度只能由證明成立（詞法綁定、型別證明、呼叫圖），無法證明就視為有副作用。"""
    model = _PurityModel(tree, source, module_loader=_purity_module_loader)
    return model.chaining_violations(
        _PURE_CALL_REASONS, _PURE_METHOD_RECEIVER_REASONS, _MUTATING_METHOD_NAMES, _EXTERNAL_CALL_ROOTS,
        _ALLOWED_SIDE_EFFECT_CHAINING,
    )


def _multi_statement_lines(source):
    """同一行開頭的 AST 敘述超過一個的行號（分號串接、單行複合敘述）。"""
    tree = ast.parse(source)
    statements = [node for node in ast.walk(tree) if isinstance(node, ast.stmt)]
    starts = [node.lineno for node in statements]
    duplicates = sorted({line for line in starts if starts.count(line) > 1})
    return duplicates


def _statement_boundary_problems(source):
    """R18-02：敘述邊界以 token 與 AST 判斷，不只比起始行。

    - tokenize：不得有 `;` 運算子 token（續行上的分號不會讓兩個敘述起始於同一行）；
    - AST：每個敘述序列中相鄰兩個敘述必須 `next.lineno > prev.end_lineno`，
      複合敘述本體的第一個敘述必須在標頭最後一行之後。
    """
    problems = []
    for token in tokenize.generate_tokens(io.StringIO(source).readline):
        if token.type == tokenize.OP and token.string == ";":
            problems.append(("semicolon", token.start[0]))
    tree = ast.parse(source)
    for node in ast.walk(tree):
        sequences = []
        header_end = getattr(node, "lineno", 0)
        for field, value in ast.iter_fields(node):
            if isinstance(value, list) and value and all(isinstance(item, ast.stmt) for item in value):
                sequences.append(value)
            elif field == "handlers" or field == "cases":
                continue
            else:
                for child in (value if isinstance(value, list) else [value]):
                    if isinstance(child, ast.AST) and not isinstance(child, (ast.stmt, ast.excepthandler, ast.match_case)):
                        for inner in ast.walk(child):
                            header_end = max(header_end, getattr(inner, "end_lineno", 0) or 0)
        for sequence in sequences:
            if not isinstance(node, ast.Module) and sequence[0].lineno <= header_end:
                problems.append(("body-on-header-line", sequence[0].lineno))
            for prev, nxt in zip(sequence, sequence[1:]):
                if nxt.lineno <= prev.end_lineno:
                    problems.append(("adjacent", nxt.lineno))
    return sorted(set(problems))


def test_r14_ab_runner_has_one_statement_per_line():
    """OD-112：runner 每行只允許一個 AST 敘述，避免用分號繞過逐行注入。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    duplicates = _multi_statement_lines(source)
    assert not duplicates, [(line, _line_text(line)) for line in duplicates]
    boundary = _statement_boundary_problems(source)
    assert not boundary, [(kind, line, _line_text(line)) for kind, line in boundary]


def test_r14_no_side_effect_chaining_in_one_statement():
    """逐敘述檢查完整運算式樹；純函式白名單的每項理由記於 `_PURE_CALL_REASONS`。

    唯一例外為 run_ab 的原始 `_record_interrupt(...) or caught.append(exc)` 敘述；理由依
    R13-02、已知限制四及 2026-12-04 編排者裁決維持原寫法，允許清單只包含該函式名與原文。
    """
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    violations, allowed = _side_effect_chaining_violations(tree, source)
    assert not violations, violations
    method_calls = {
        (node.func.attr, ast.unparse(node.func.value))
        for node in ast.walk(tree)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
        and node.func.attr in {method for method, _receiver in _PURE_METHOD_RECEIVER_REASONS}
    }
    assert method_calls == set(_PURE_METHOD_RECEIVER_REASONS), (method_calls, _PURE_METHOD_RECEIVER_REASONS)
    module_functions = {node.name for node in tree.body
                        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))}
    assert not (module_functions & set(_PURE_CALL_REASONS)), module_functions & set(_PURE_CALL_REASONS)
    assert "platform.platform" not in _PURE_CALL_REASONS and "platform.machine" not in _PURE_CALL_REASONS
    assert "os.geteuid" not in _PURE_CALL_REASONS
    assert len(allowed) == 1 and allowed[0][0] == (
        "run_ab", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)"
    ), allowed
    rationale = allowed[0][1]
    assert all(fragment in rationale for fragment in ("R13-02", "已知限制四", "2026-12-04")), rationale

    negative_source = "def sample():\n    a() or b.append(x)\n"
    negative_tree = ast.parse(negative_source)
    negative_violations, negative_allowed = _side_effect_chaining_violations(negative_tree, negative_source)
    assert negative_violations and not negative_allowed, negative_violations

    pure_source = "def sample(x, values):\n    result = x + 1 < max(values, min(values))\n"
    pure_violations, pure_allowed = _side_effect_chaining_violations(ast.parse(pure_source), pure_source)
    assert not pure_violations and not pure_allowed, pure_violations

    runner_source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    terra_source = (runner_source + "\n\ndef terra_negative(side_results):\n"
                    "    return [( _side_report(side, Path('.'), {}), _side_report(side, Path('.'), {}) )[0] "
                    "for side in side_results]\n")
    terra_violations, terra_allowed = _side_effect_chaining_violations(ast.parse(terra_source), terra_source)
    assert any(owner == "terra_negative" and operations.count("_side_report") == 2
               for owner, _line, _text, operations in terra_violations), terra_violations
    assert not any(owner == "terra_negative" for (owner, _text), _reason in terra_allowed), terra_allowed


@pytest.mark.parametrize(
    "sample",
    [
        "def sample(progress, dut_state, instance):\n"
        "    progress.cleanup_returned = list(map(_text, dut_state.cleanup_instance("
        "instance if setattr(progress, 'cleanup_entered', True) is None else instance)))\n",
        "def sample():\n    f(g())\n",
        "def sample(x):\n    result = x if a() else b()\n",
        "def sample():\n    (y := h()) and k()\n",
        "def sample():\n    with a(), b():\n        pass\n",
    ],
    ids=["terra-cleanup-argument-mutation", "nested-call-arguments", "if-expression",
         "named-expression-and-boolop", "multiple-with-contexts"],
)
def test_r15_03_complete_statement_tree_rejects_required_negative_samples(sample):
    """呼叫參數、IfExp、NamedExpr 與多個 with context 都屬同一敘述完整樹。"""
    violations, allowed = _side_effect_chaining_violations(ast.parse(sample), sample)
    assert violations and not allowed, (sample, violations, allowed)


@_settrace_only
@pytest.mark.parametrize("mode", ["single", "double"], ids=["single-scan", "double-scan"])
def test_r14_01_scan_entries_judge_independent_secured_observer(tmp_path, monkeypatch, mode):
    """從兩個實際掃描入口驗 I8；假產品旗標延後時，trace 的安全證明仍會送入判斷器。"""
    record_dir = tmp_path / "record"
    record_dir.mkdir()
    _patch_out_dir_stat(monkeypatch, record_dir / "out", mode=0o700)
    record = _scan_record(record_dir, monkeypatch, "all-pass")
    injected = KeyboardInterrupt("R14 late secured flag")

    def late_product_flag(flags, _outcome, out_dir):
        flags["product_output_secured"] = False
        flags["secured_at_injection"] = False
        flags["report_attempts"] = {1}
        (out_dir / "ab-report.json").unlink(missing_ok=True)

    if mode == "single":
        target = next(key for key in record.keys if key[0] == "run_ab"
                      and _line_text(key[1]) == 'phase = "main"')
        (tmp_path / "single").mkdir()
        violations = _scan_inject(
            tmp_path / "single", monkeypatch, "all-pass", target, injected,
            before_judge=late_product_flag,
        )
        assert any(item.startswith("8:") for item in violations), violations
        return

    handlers = [handler for handler in _baseexception_handlers()
                if handler["qualname"] == "_call_dependency"]
    assert handlers
    (tmp_path / "double-entry").mkdir()
    entry = _hscan_find_entry(tmp_path / "double-entry", monkeypatch, handlers[0], {})
    assert entry is not None, handlers[0]["locator"]
    scenario, key_k, window = entry
    assert window
    (tmp_path / "double").mkdir()
    scan, violations = _hscan_run(
        tmp_path / "double", monkeypatch, scenario, handlers[0], key_k,
        key_s=window[0], before_judge=late_product_flag,
    )
    assert scan.secure_proven, "雙注入未觀察到獨立的安全證明"
    assert any(item.startswith("8:") for item in violations), violations


_R14_RETURN_OBSERVED_DEPENDENCIES = (
    "run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup",
)
_R14_RETURN_OBSERVED_POSITIONS = ("call-before", "dependency-internal", "return-before-flag")


@pytest.mark.parametrize("point", _R14_RETURN_OBSERVED_DEPENDENCIES)
@pytest.mark.parametrize("position", _R14_RETURN_OBSERVED_POSITIONS)
def test_r14_02_return_observed_dependency_retries_after_k(tmp_path, monkeypatch, point, position):
    """三組只依包裝是否觀察到外部返回補做；三個中斷點最多呼叫兩次並標出 attempt=2。"""
    from tools.stage3 import dut_state, jsonio

    env = _env(tmp_path)
    injected = KeyboardInterrupt(f"{point} {position}")
    calls = []
    clock = fakes.FakeClock()
    probe = fakes_suites.RecordingProbe()

    def context_matches(context):
        if context is None or context[2] != point:
            return False
        return point.startswith("run.") or (context[0] == 1 and context[1] == "A")

    def count_external(original):
        def wrapped(*args, **kwargs):
            context = ab_runner._EVENT_CONTEXT.get()
            if not context_matches(context):
                return original(*args, **kwargs)
            calls.append(context[3])
            if position == "dependency-internal" and len(calls) == 1:
                raise injected
            return original(*args, **kwargs)
        return wrapped

    if point == "run.output_inventory":
        monkeypatch.setattr(ab_runner, "_output_files", count_external(ab_runner._output_files))
        marker_text = ('inventory_outcome["returned"] = True', 'return inventory_outcome["value"]')
        marker_code = _nested_code(ab_runner.run_ab.__code__, ".inventory")
        call_text = 'inventory_outcome["value"] = _output_files(output, state.notes, required_paths=required)'
        call_code = marker_code
    elif point == "run.finished_at":
        monkeypatch.setattr(ab_runner, "_timestamp", count_external(ab_runner._timestamp))
        marker_text = ('finished["primary_returned"] = True', 'return finished["primary_value"]')
        marker_code = _nested_code(ab_runner.run_ab.__code__, ".finish_timestamp")
        call_text = 'finished["primary_value"] = _timestamp(now)'
        call_code = marker_code
    elif point == "run.finished_at_fallback":
        original_timestamp = ab_runner._timestamp

        def fail_primary_timestamp(source):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == "run.finished_at":
                raise RuntimeError("force fallback timestamp")
            return original_timestamp(source)

        monkeypatch.setattr(ab_runner, "_timestamp", fail_primary_timestamp)
        monkeypatch.setattr(jsonio, "utc_now_iso", count_external(jsonio.utc_now_iso))
        marker_text = ('finished["fallback_returned"] = True', 'return finished["fallback_value"]')
        marker_code = _nested_code(ab_runner.run_ab.__code__, ".fallback_timestamp")
        call_text = 'finished["fallback_value"] = jsonio.utc_now_iso()'
        call_code = marker_code
    else:
        monkeypatch.setattr(dut_state, "cleanup_instance", count_external(dut_state.cleanup_instance))
        marker_text = ("progress.cleanup_return_observed = True", "return progress.cleanup_returned")
        marker_code = _nested_code(ab_runner._run_side.__code__, ".cleanup_instance")
        call_text = "value = function(*args, **call_kwargs)"
        call_code = _nested_code(ab_runner._call_dependency.__code__, "_call_dependency")

    def now_source():
        return clock.iso()

    def call_run():
        with env.frozen_checks():
            return ab_runner.run_ab(
                env.manifest, out_dir=tmp_path / "out", repo_root=env.repo,
                run=env.runner, spawn=env.runner.spawn, probe=probe, clock=clock.now,
                sleep=clock.sleep, now=now_source,
            )

    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8").splitlines()
    if position == "call-before":
        target_code = call_code
        target_text = call_text
        target_scope = ((None, None, point, 1) if point.startswith("run.") else (1, "A", point, 1))
    elif position == "return-before-flag":
        target_code = marker_code
        target_text = marker_text
        target_scope = ((None, None, point, 1) if point.startswith("run.") else (1, "A", point, 1))
    else:
        target_code = None
        target_text = ""
        target_scope = None

    outcome = {}
    if target_code is not None:
        start, end = _code_span(target_code)
        if position == "return-before-flag":
            marker_texts = marker_text if isinstance(marker_text, tuple) else (marker_text,)
            target_text = next((text for text in marker_texts
                                if any(start <= number <= end and line.strip() == text
                                       for number, line in enumerate(source, 1))), None)
            assert target_text is not None, marker_texts
        lines = [number for number, line in enumerate(source, 1)
                 if start <= number <= end and line.strip() == target_text]
        assert len(lines) == 1, (target_text, lines)
        scan = _LineScan((target_code.co_qualname, lines[0], target_scope), injected)
        try:
            outcome["result"] = scan.run(call_run)
        except BaseException as exc:  # noqa: BLE001 - 驗證最早的中斷物件
            outcome["raised"] = exc
        assert scan.injected, (point, position, target_text)
    else:
        try:
            outcome["result"] = call_run()
        except BaseException as exc:  # noqa: BLE001 - 驗證依賴內部中斷出口
            outcome["raised"] = exc

    assert outcome.get("raised") is injected, (point, position, outcome)
    assert 1 <= len(calls) <= 2, (point, position, calls)
    expected_calls = ([2] if position == "call-before" else
                      [1, 2] if position == "dependency-internal" else [1])
    assert calls == expected_calls, (point, position, calls)
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file(), (point, position)
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] != "PASS", (point, position, report["verdict"])
    retries = [event for event in report["events"] if event["point"] == point and event["attempt"] == 2]
    if position == "return-before-flag":
        assert not retries, (point, position, retries)
        saved = [event for event in report["events"] if event["point"] == point and event["attempt"] == 1]
        assert any(event["kind"] in {"observation", "exception", "exception_backfill"}
                   for event in saved), (point, position, saved)
    else:
        assert retries and any(event["kind"] == "observation" for event in retries), (point, position, retries)


def _r14_force_posix_cleanup(monkeypatch, tmp_path, dut_state):
    """讓 T5 暫存目錄清理測試在 POSIX 與 Windows 上都使用安全的 tmp_path。"""
    real_os = os

    class PosixOsProxy:
        name = "posix"

        def __getattr__(self, name):
            return getattr(real_os, name)

    monkeypatch.setattr(dut_state, "os", PosixOsProxy())
    monkeypatch.setattr(dut_state, "_SHORT_TMP", tmp_path)
    original_mkdtemp = dut_state.tempfile.mkdtemp

    def local_mkdtemp(*args, **kwargs):
        kwargs["dir"] = tmp_path
        return original_mkdtemp(*args, **kwargs)

    monkeypatch.setattr(dut_state.tempfile, "mkdtemp", local_mkdtemp)


def _r14_cleanup_instance(dut_state, root, run_dir):
    root.mkdir(parents=True)
    run_dir.mkdir()
    report_dir = root / "report"
    report_dir.mkdir()
    (root / "run-dir.txt").write_text(str(run_dir), encoding="utf-8")
    metadata = os.lstat(run_dir)
    instance = dut_state.Instance(
        side="A", round=1, root=root,
        env={"SERIALWRAP_RUN_DIR": str(run_dir), "SERIALWRAP_PROFILE_DIR": str(root / "profiles")},
        report_dir=report_dir, run_dir_identity=(metadata.st_dev, metadata.st_ino),
    )
    return instance


def test_r14_cleanup_instance_remains_reentrant_for_complete_and_partial_cleanup(tmp_path, monkeypatch):
    """若 `dut_state.cleanup_instance` 的行為改了，這格要變紅；cleanup 返回語意的補做依賴此可重入性（2026-12-04 裁決）。"""
    from tools.stage3 import dut_state

    _r14_force_posix_cleanup(monkeypatch, tmp_path, dut_state)
    complete = _r14_cleanup_instance(dut_state, tmp_path / "complete-root", tmp_path / "sw-ab-complete")
    assert dut_state.cleanup_instance(complete) == []
    assert dut_state.cleanup_instance(complete) == []

    partial = _r14_cleanup_instance(dut_state, tmp_path / "partial-root", tmp_path / "sw-ab-partial")
    run_dir = Path(partial.env["SERIALWRAP_RUN_DIR"])
    (run_dir / "partially-removed").write_text("x", encoding="utf-8")
    (run_dir / "partially-removed").unlink()
    (partial.root / "run-dir.txt").write_text("changed after partial cleanup", encoding="utf-8")
    assert dut_state.cleanup_instance(partial) == ["run dir cleanup failed"]


def test_r14_cleanup_partial_k_retries_and_records_violation(tmp_path, monkeypatch):
    """cleanup 第一次部分清理後被 K 打斷，補做要記錄真實違規並重拋原 K。"""
    from tools.stage3 import dut_state

    _r14_force_posix_cleanup(monkeypatch, tmp_path, dut_state)
    env = _env(tmp_path)
    injected = KeyboardInterrupt("cleanup interrupted after partial work")
    original_cleanup = dut_state.cleanup_instance
    calls = []
    active_instance = {}

    def partial_delete(run_dir):
        path = Path(run_dir)
        marker = path / "partially-removed"
        marker.write_text("x", encoding="utf-8")
        marker.unlink()
        instance = active_instance["value"]
        (instance.root / "run-dir.txt").write_text("changed after partial cleanup", encoding="utf-8")
        raise injected

    def cleanup(instance, *args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        calls.append(context[3] if context and context[2] == "side.cleanup" else None)
        active_instance["value"] = instance
        return original_cleanup(instance, *args, **kwargs)

    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup)
    monkeypatch.setattr(dut_state, "_delete_run_dir", partial_delete)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    assert calls == [1, 2], calls
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    side_a = next(side for side in report["sides"] if side["label"] == "A" and side["round"] == 1)
    assert "run dir cleanup failed" in side_a["cleanup_violations"], side_a
    assert report["verdict"] != "PASS"
    events = [event for event in report["events"] if event["point"] == "side.cleanup"]
    assert any(event["kind"] == "exception" and event["exception_type"] == "KeyboardInterrupt"
               and event["attempt"] == 1 for event in events), events
    assert any(event["kind"] == "observation" and event["attempt"] == 2 for event in events), events


def test_r15_i9_return_observation_requires_one_redo():
    """I9 下限的反向敏感度：未觀察返回的已中斷呼叫必須有 attempt=2。"""
    injected = KeyboardInterrupt("missing redo reverse sensitivity")
    flags = {
        "cleaned": [], "instances": [], "renamed_at_injection": True,
        "secured_at_injection": False, "secured_observed": False,
        "report_attempts": {1}, "dependency_calls": [],
        "return_redos": [("run.output_inventory", None, None, 2)],
    }
    out_dir = Path("unused-r15-output")
    violations = _scan_violations(
        {"raised": injected}, injected, flags, [], {}, out_dir,
    )
    assert any(item.startswith("9:未補做") for item in violations), violations


@_settrace_only
def test_r15_i9_double_injection_keeps_outer_guard_redo_requirement(tmp_path, monkeypatch):
    """雙注入由外層 guard 依 K／S 後的持久返回狀態恰好補做列冊一次。"""
    target = _r15_record_outer_target(tmp_path, monkeypatch, "run.output_inventory")
    handlers = [item for item in _baseexception_handlers()
                if item["qualname"].endswith(".guard")
                and item["text"].startswith("_record_interrupt(state, exc,")]
    assert len(handlers) == 1, handlers
    handler = handlers[0]
    source_lines = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8").splitlines()
    s_line = next(
        number for number in range(handler["body"][0], handler["body"][1] + 1)
        if "_emit_exception(state, point, exc" in source_lines[number - 1]
    )
    key_s = (handler["qualname"], s_line)
    attempts = []
    original = ab_runner._output_files

    def counted(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.output_inventory":
            attempts.append(context[3])
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_output_files", counted)
    (tmp_path / "double").mkdir()
    scan, violations = _hscan_run(
        tmp_path / "double", monkeypatch, "all-pass", handler, target, key_s=key_s,
    )
    assert scan.injected_s
    assert attempts == [2], attempts
    assert not any(item.startswith("9:") for item in violations), violations
    report = json.loads((tmp_path / "double" / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] != "PASS"
    assert {event["exception_type"] for event in report["events"] if event.get("exception_type")} >= {
        "KeyboardInterrupt", "SystemExit",
    }


def _r15_record_outer_target(tmp_path, monkeypatch, point):
    from tools.stage3 import ab_runner as runner_module

    with monkeypatch.context() as patch:
        env, _flags, _calls, _captured = _scan_prepare(tmp_path / "record", patch, "all-pass")
        if point == "run.finished_at_fallback":
            original = runner_module._timestamp

            def force_fallback(now):
                context = runner_module._EVENT_CONTEXT.get()
                if context is not None and context[2] == "run.finished_at":
                    raise RuntimeError("force finish timestamp fallback")
                return original(now)

            patch.setattr(runner_module, "_timestamp", force_fallback)
        recording = _LineScan()
        try:
            recording.run(lambda: _run(tmp_path / "record", env))
        except BaseException:
            pass

    wanted = {
        "run.output_inventory": (".call_inventory", "ok, value, event = _call_dependency(", 1),
        "run.finished_at": (".record_finished_at", "ok, value, _event = _call_dependency(", 1),
        "run.finished_at_fallback": (".record_finished_at", "ok, value, _event = _call_dependency(", 2),
        "side.cleanup": (".stage_cleanup", "cleanup_ok, cleanup_value = dependency(", 1),
    }[point]
    suffix, text, occurrence_wanted = wanted
    matches = []
    for key in recording.keys:
        qualname, lineno, _scope = key
        if not qualname.endswith(suffix) or _line_text(lineno) != text:
            continue
        root_code = (runner_module._run_side.__code__ if point == "side.cleanup"
                     else runner_module.run_ab.__code__)
        start, _end = _code_span(next(code for code in _all_codes(root_code)
                                      if code.co_qualname == qualname))
        occurrence = sum(1 for line in range(start, lineno + 1) if _line_text(line) == text)
        if occurrence == occurrence_wanted:
            matches.append(key)
    assert matches, (point, recording.keys)
    return matches[0]


def _all_codes(root_code):
    pending = [root_code]
    while pending:
        code = pending.pop()
        yield code
        pending.extend(value for value in code.co_consts if isinstance(value, type(root_code)))


@_settrace_only
@pytest.mark.parametrize("point", [
    "run.output_inventory", "run.finished_at", "run.finished_at_fallback", "side.cleanup",
])
@pytest.mark.parametrize("exception_kind", ["K", "S"], ids=["keyboard-interrupt", "system-exit"])
def test_r15_01_outer_guard_interruption_retries_by_return_state(
    tmp_path, monkeypatch, point, exception_kind,
):
    """三組外層呼叫敘述前的 K/S 都補做一次，attempt=2，且保留最早物件。"""
    from tools.stage3 import dut_state, jsonio

    target = _r15_record_outer_target(tmp_path, monkeypatch, point)
    env, flags, calls, captured = _scan_prepare(tmp_path / "execute", monkeypatch, "all-pass")
    if point == "run.finished_at_fallback":
        original_timestamp = ab_runner._timestamp

        def force_fallback(now):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == "run.finished_at":
                raise RuntimeError("force finish timestamp fallback")
            return original_timestamp(now)

        monkeypatch.setattr(ab_runner, "_timestamp", force_fallback)

    attempts = {"primary": [], "target": []}
    if point == "run.output_inventory":
        original = ab_runner._output_files

        def counted(*args, **kwargs):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == point:
                attempts["target"].append(context[3])
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, "_output_files", counted)
    elif point == "run.finished_at":
        original = ab_runner._timestamp

        def counted(now):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == point:
                attempts["target"].append(context[3])
            return original(now)

        monkeypatch.setattr(ab_runner, "_timestamp", counted)
    elif point == "run.finished_at_fallback":
        original_primary = ab_runner._timestamp

        def counted_primary(now):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == "run.finished_at":
                attempts["primary"].append(context[3])
            return original_primary(now)

        monkeypatch.setattr(ab_runner, "_timestamp", counted_primary)
        original_fallback = jsonio.utc_now_iso

        def counted_fallback(*args, **kwargs):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == point:
                attempts["target"].append(context[3])
            return original_fallback(*args, **kwargs)

        monkeypatch.setattr(jsonio, "utc_now_iso", counted_fallback)
    else:
        original = dut_state.cleanup_instance

        def counted(instance, *args, **kwargs):
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[2] == point and context[1] == "A":
                attempts["target"].append(context[3])
            return original(instance, *args, **kwargs)

        monkeypatch.setattr(dut_state, "cleanup_instance", counted)

    injected = KeyboardInterrupt(f"R15 outer {point}") if exception_kind == "K" else SystemExit(23)
    scan = _LineScan(target, injected)

    def on_inject():
        flags["fail_at_injection"] = flags["verified_fail"]
        flags["renamed_at_injection"] = flags["renamed"]
        flags["secured_at_injection"] = _scan_secured_at_injection(scan)
        redo = _scan_return_redo_requirement(scan)
        if redo is not None:
            flags["return_redos"].append(redo)

    scan.on_inject = on_inject
    outcome = {}
    try:
        outcome["result"] = scan.run(lambda: _run(tmp_path / "execute", env))
    except BaseException as exc:  # noqa: BLE001 - 必須重拋首個注入物件
        outcome["raised"] = exc
    _scan_remove_leaked_run_dirs(flags["instances"])
    flags["secured_observed"] = scan.secure_proven

    report_path = tmp_path / "execute" / "out" / "ab-report.json"
    assert scan.injected, (point, target)
    assert outcome.get("raised") is injected
    expected_redo = (point, None, None, 2) if point.startswith("run.") else (point, 1, "A", 2)
    assert flags["return_redos"] == [expected_redo]
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] != "PASS"
    assert any(event["exception_type"] == type(injected).__name__
               and event["kind"] in {"exception", "exception_backfill"} for event in report["events"])
    assert attempts["target"] == [2], (point, attempts)
    assert len(attempts["target"]) <= 2
    if point == "run.finished_at_fallback":
        assert attempts["primary"] == [1], attempts
    assert any(event["point"] == point and event["attempt"] == 2
               and event["kind"] in {"observation", "exception"} for event in report["events"])
    violations = _scan_violations(outcome, injected, flags, calls, captured, report_path.parent)
    assert not any(item.startswith("9:") for item in violations), violations


@_settrace_only
@_monitoring_only
def _r15_redo_report(tmp_path):
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    return report, [(event["point"], event["kind"], event["attempt"]) for event in report["events"]]


@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r15_redo_interrupted_inventory_still_records_incomplete(tmp_path, monkeypatch, exception_type):
    """回歸防護（修前已綠）：列冊的補做（attempt=2）也被中斷時，`run.output_inventory_incomplete` 仍須成立。

    2026-12-04 編排者條件：返回語意的補做不得讓「列冊不完整」變成永遠不會出現的死路。
    """
    env = _env(tmp_path)
    raised = []

    def interrupted(*args, **kwargs):
        raised.append(exception_type("inventory interrupted"))
        raise raised[-1]

    monkeypatch.setattr(ab_runner, "_output_files", interrupted)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert len(raised) == 2 and excinfo.value is raised[0]
    report, events = _r15_redo_report(tmp_path)
    assert report["verdict"] != "PASS"
    assert [(point, attempt) for point, kind, attempt in events if point == "run.output_inventory"] == [
        ("run.output_inventory", 1), ("run.output_inventory", 2),
    ]
    assert any(point == "run.output_inventory_incomplete" and kind == "derived" for point, kind, _ in events)


@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r15_redo_interrupted_primary_time_falls_back(tmp_path, monkeypatch, exception_type):
    """回歸防護（修前已綠）：結束時間主來源的補做也被中斷時，照舊降級到 fallback。"""
    env = _env(tmp_path)
    original = ab_runner._timestamp
    raised = []

    def interrupted(now):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.finished_at":
            raised.append(exception_type("primary time interrupted"))
            raise raised[-1]
        return original(now)

    monkeypatch.setattr(ab_runner, "_timestamp", interrupted)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert len(raised) == 2 and excinfo.value is raised[0]
    report, events = _r15_redo_report(tmp_path)
    assert report["verdict"] != "PASS"
    assert [attempt for point, _kind, attempt in events if point == "run.finished_at"] == [1, 2]
    assert ("run.finished_at_fallback", "observation", 1) in events


@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r15_redo_interrupted_fallback_time_degrades_to_started_at(tmp_path, monkeypatch, exception_type):
    """回歸防護（修前已綠）：fallback 的補做也被中斷時，結束時間照舊退回開始時間。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    original_timestamp = ab_runner._timestamp
    original_utc = jsonio.utc_now_iso
    raised = []

    def primary_down(now):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.finished_at":
            raise RuntimeError("primary time down")
        return original_timestamp(now)

    def fallback_interrupted(*args, **kwargs):
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[2] == "run.finished_at_fallback":
            raised.append(exception_type("fallback time interrupted"))
            raise raised[-1]
        return original_utc(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_timestamp", primary_down)
    monkeypatch.setattr(jsonio, "utc_now_iso", fallback_interrupted)
    with pytest.raises(BaseException) as excinfo:
        _run(tmp_path, env)
    assert len(raised) == 2 and excinfo.value is raised[0]
    report, events = _r15_redo_report(tmp_path)
    assert report["verdict"] != "PASS"
    assert [attempt for point, _kind, attempt in events if point == "run.finished_at_fallback"] == [1, 2]
    assert report["finished_at"] == report["started_at"]


@_settrace_only
@pytest.mark.parametrize("point", ["run.output_inventory", "side.cleanup"])
@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r16_01_saved_violation_is_not_overwritten_by_retry(tmp_path, monkeypatch, point, exception_type):
    """返回值中的列冊／cleanup 違規一保存就成立；下一敘述收到 K/S 不得補做覆寫。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "saved-return-violation")
    if point == "run.output_inventory":
        scope = (None, None, point, 1)
        qualname = "run_ab.<locals>.inventory"
        boundary = ('inventory_outcome["returned"] = True', 'return inventory_outcome["value"]')
    else:
        scope = (1, "A", point, 1)
        qualname = None
        boundary = ("progress.cleanup_return_observed = True", "return progress.cleanup_returned")
    boundary_text = next((text for text in boundary
                          if any((key[0] == qualname if qualname else
                                  key[0].endswith(".stage_cleanup.<locals>.cleanup_instance"))
                                 and key[2] == scope and _line_text(key[1]) == text
                                 for key in record.keys)), None)
    assert boundary_text is not None, (point, record.keys)
    targets = [key for key in record.keys if (key[0] == qualname if qualname else
                                                key[0].endswith(".stage_cleanup.<locals>.cleanup_instance"))
               and key[2] == scope and _line_text(key[1]) == boundary_text]
    assert len(targets) == 1, (point, targets)
    injected = exception_type(f"saved {point} violation")
    observed = {}

    def capture(flags, _outcome, _out_dir):
        observed["attempts"] = list(flags["saved_return_calls"][point])

    (tmp_path / "case").mkdir()
    violations = _scan_inject(
        tmp_path / "case", monkeypatch, "saved-return-violation", targets[0], injected,
        before_judge=capture,
    )
    assert observed["attempts"] == [1], (point, observed)
    assert not violations, violations
    report = json.loads((tmp_path / "case" / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] != "PASS"
    if point == "run.output_inventory":
        assert any(event["point"] == point and event["verdict"] == "INFRA_ERROR"
                   for event in report["events"]), report["events"]
    else:
        side = next(row for row in report["sides"] if row["round"] == 1 and row["label"] == "A")
        assert "run dir cleanup failed" in side["cleanup_violations"], side
        assert any(event["point"] == "side.cleanup_result" and event["verdict"] == "INFRA_ERROR"
                   for event in report["events"]), report["events"]


def _inside_record_inventory(frame):
    while frame is not None:
        if frame.f_code.co_qualname == "run_ab.<locals>.record_inventory":
            return True
        frame = frame.f_back
    return False


def _record_inventory_source_window():
    """由 AST 取得列冊入冊範圍與候選事件提交點前後的行號。"""
    tree = ast.parse(Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8"))
    matches = [node for node in ast.walk(tree)
               if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
               and node.name == "record_inventory"]
    assert len(matches) == 1, matches
    function = matches[0]
    finish = [node.lineno for node in ast.walk(function)
              if isinstance(node, ast.Assign)
              and any(isinstance(target, ast.Name) and target.id == "inventory_recorded"
                      for target in node.targets)
              and isinstance(node.value, ast.Constant) and node.value.value is True]
    assert len(finish) == 1, finish
    candidate = next(node for node in ast.walk(tree)
                     if isinstance(node, ast.FunctionDef) and node.name == "_emit_candidate")
    journal_class = next(node for node in ast.walk(tree)
                         if isinstance(node, ast.ClassDef) and node.name == "_EventJournal")
    journal = next(node for node in journal_class.body
                   if isinstance(node, ast.FunctionDef) and node.name == "emit")
    commit = next(node for node in ast.walk(journal)
                  if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)
                  and isinstance(node.value.func, ast.Attribute) and node.value.func.attr == "append"
                  and isinstance(node.value.func.value, ast.Attribute)
                  and node.value.func.value.attr == "events")
    statements = journal.body
    commit_index = statements.index(commit)
    assert commit_index + 1 < len(statements) and isinstance(statements[commit_index + 1], ast.Return)
    after_commit = statements[commit_index + 1]
    return (function, function.body[0].lineno, finish[0],
            candidate.body[0].lineno, candidate.body[-1].end_lineno,
            commit.lineno, after_commit.lineno)


@_settrace_only
@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r16_01_saved_inventory_violation_survives_every_recording_line(
    tmp_path, monkeypatch, exception_type,
):
    """每個列冊入冊敘述及事件提交前後收到 K/S，都保留已保存的違規與同一中斷物件。"""
    (function, first_line, last_line, candidate_first, candidate_last,
     journal_commit, journal_after_commit) = _record_inventory_source_window()
    record = _scan_record(tmp_path / "record", monkeypatch, "saved-return-violation",
                          accept=_inside_record_inventory)
    targets = [key for key in record.keys
               if ((key[0] == "run_ab.<locals>.record_inventory"
                    and first_line <= key[1] <= last_line)
                   or (key[0] == "_emit_candidate" and candidate_first <= key[1] <= candidate_last)
                   or (key[0] == "_EventJournal.emit"
                       and key[1] in {journal_commit, journal_after_commit}))]
    assert targets, (function.name, first_line, last_line, record.keys)

    failures = []
    for index, target in enumerate(targets):
        cell = tmp_path / f"{exception_type.__name__}-{index}"
        cell.mkdir(parents=True)
        injected = exception_type(f"saved inventory violation at {target[0]}:{target[1]}")
        violations = _scan_inject(
            cell, monkeypatch, "saved-return-violation", target, injected,
            accept=_inside_record_inventory,
        )
        report_path = cell / "out" / "ab-report.json"
        if not report_path.is_file():
            failures.append((target, "報告不存在", violations))
            continue
        report = json.loads(report_path.read_text(encoding="utf-8"))
        observations = [event for event in report.get("events", ())
                        if event.get("point") == "run.output_inventory"
                        and event.get("verdict") == "INFRA_ERROR"]
        if report.get("verdict") == "PASS":
            failures.append((target, "最終為 PASS", violations))
        if len(observations) != 1 or observations[0].get("attempt") != 1:
            failures.append((target, "列冊觀察事件非恰一筆 attempt=1", observations, violations))
        if not any(event.get("point") == "run.output_inventory_incomplete"
                   and event.get("kind") == "derived" for event in report.get("events", ())):
            failures.append((target, "derived incomplete 未保留", report.get("events", ())))
        if violations:
            failures.append((target, "全域不變式違反", violations))
    assert not failures, f"record_inventory 逐行注入失敗（{len(targets)} 個位置，K/S）：{failures}"


@_settrace_only
def test_r16_03_scan_flags_missing_cleanup_retry_from_dependency_interior(tmp_path, monkeypatch):
    """真實 cleanup 依賴內收到 K 且未保存返回值時，I9 應由掃描輸入要求 attempt=2。"""
    from tools.stage3 import dut_state

    injected = KeyboardInterrupt("cleanup dependency interior")
    case_dir = tmp_path / "case"
    case_dir.mkdir()
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(case_dir, patch, "all-pass")
        original_cleanup = dut_state.cleanup_instance

        def interrupt_cleanup(instance, *args, **kwargs):
            original_cleanup(instance, *args, **kwargs)
            raise injected

        patch.setattr(dut_state, "cleanup_instance", interrupt_cleanup)
        counted_dependency = ab_runner._call_dependency

        def disable_cleanup_redo(state, point, function, *args, **kwargs):
            outcome = counted_dependency(state, point, function, *args, **kwargs)
            if point == "side.cleanup" and kwargs.get("attempt") == 1 and outcome[1] is injected:
                frame = sys._getframe(1)
                while frame is not None and frame.f_locals.get("progress") is None:
                    frame = frame.f_back
                assert frame is not None
                frame.f_locals["progress"].cleanup_attempts = 3
            return outcome

        patch.setattr(ab_runner, "_call_dependency", disable_cleanup_redo)
        scan = _LineScan()
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(case_dir, env))
        except BaseException as exc:  # noqa: BLE001 - 掃描核對最早 K
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        flags["secured_observed"] = scan.secure_proven
        violations = _scan_violations(outcome, injected, flags, calls, captured, case_dir / "out")
    assert any(item.startswith("9:未補做 side.cleanup attempt=2") for item in violations), violations


@_monitoring_only
@_settrace_only
def test_r16_05_monitoring_observes_proof_after_last_injection(tmp_path):
    """可達性：安全輸出前的真實 handler 不會留下再次送入 S 的路徑；以受控探針驗監測生命週期。

    trace 注入 K 後，探針再接住 S；安全真值只在兩次注入後才返回，PY_RETURN callback 必須仍生效。
    """
    first = KeyboardInterrupt("probe K")
    second = SystemExit(13)
    observations = []

    def secure_probe():
        try:
            trace_injection_point = True
        except KeyboardInterrupt as exc:
            assert exc is first
            observations.append(("K", scan.secure_proven))
        try:
            raise second
        except SystemExit as exc:
            assert exc is second
            scan.injected_s = True
            observations.append(("S", scan.secure_proven))
        safe = True
        return safe

    source_lines = linecache.getlines(secure_probe.__code__.co_filename)
    marker = "trace_injection_point = True"
    target_lineno = next(number for number in range(secure_probe.__code__.co_firstlineno,
                                                     secure_probe.__code__.co_firstlineno + len(source_lines))
                         if linecache.getline(secure_probe.__code__.co_filename, number).strip() == marker)
    evidence_dir = tmp_path / "proof-dir"
    evidence_dir.mkdir(mode=0o700)
    metadata = os.lstat(evidence_dir)
    scan = _LineScan((secure_probe.__code__.co_qualname, target_lineno, None), first,
                     with_scope=False, monitor_code=secure_probe.__code__, output_dir=evidence_dir)
    scan.created_output_identity = (metadata.st_dev, metadata.st_ino)
    assert scan.secure_proven is False
    assert scan.run(secure_probe) is True
    assert scan.injected and scan.injected_s
    assert observations == [("K", False), ("S", False)], observations
    assert _scan_secured_at_injection(scan) is True


@_settrace_only
@_monitoring_only
def test_r15_02_single_scan_observes_safety_proved_after_chmod_interrupt(tmp_path, monkeypatch):
    """真實路徑：K 在 chmod 前被 secure_output 接住；monitoring 仍觀察到其後才成立的安全證明。

    這格證明真實 `secure_output` 上的單注入觀察。secure_output 只在 POSIX 執行 chmod，
    「中斷被接住後仍繼續證明安全」的真實路徑只存在於 POSIX。非 POSIX 上這格不略過
    （core_portable 不得有平台 skip），改為斷言該注入點確實不存在。掃描器在各平台的觀察能力，
    由 test_r15_02_single_scan_observes_safety_proved_after_lstat_interrupt 的受控探針證明。
    """
    record_dir = tmp_path / "record"
    record_dir.mkdir()
    record = _scan_record(record_dir, monkeypatch, "all-pass")
    chmod_keys = [key for key in record.keys if key[0].endswith(".secure_output")
                  and _line_text(key[1]) == "output.chmod(0o700)"]
    if os.name != "posix":
        assert chmod_keys == []
        return
    assert chmod_keys
    chmod_key = chmod_keys[0]
    injected = KeyboardInterrupt("R15 before chmod")
    observed = {}

    def no_report_substitute(flags, _outcome, out_dir):
        observed["secured"] = flags["secured_observed"]
        flags["report_attempts"].clear()
        (out_dir / "ab-report.json").unlink(missing_ok=True)

    (tmp_path / "single").mkdir()
    violations = _scan_inject(
        tmp_path / "single", monkeypatch, "all-pass", chmod_key, injected,
        before_judge=no_report_substitute,
    )
    assert observed.get("secured") is True
    assert any(item.startswith("8:") for item in violations), violations


@_settrace_only
@_monitoring_only
def test_r15_02_single_scan_observes_safety_proved_after_lstat_interrupt(tmp_path):
    """受控探針：證明掃描器在各平台（含原生 Windows）都能觀察注入後才成立的安全證明。

    第一次 lstat 後注入 K，第二次 lstat 後才成立安全證明，由 PY_RETURN 確認監測器在 K 被接住後
    仍看得到安全真值。真實 secure_output 上的單注入觀察，由
    test_r15_02_single_scan_observes_safety_proved_after_chmod_interrupt 證明（只在 POSIX 有該路徑）。
    """
    target = tmp_path / "lstat-target"
    target.mkdir(mode=0o700)
    metadata = os.lstat(target)
    injected = KeyboardInterrupt("R16 between lstat calls")
    caught = []

    def secure_output_probe():
        allocated = target.lstat()
        try:
            lstat_interrupt_point = True
        except KeyboardInterrupt as exc:
            assert exc is injected
            caught.append(exc)
        secured = target.lstat()
        safe = caught == [injected] and allocated.st_ino == secured.st_ino
        return safe

    source_lines = linecache.getlines(secure_output_probe.__code__.co_filename)
    marker = "lstat_interrupt_point = True"
    target_lineno = next(number for number in range(secure_output_probe.__code__.co_firstlineno,
                                                     secure_output_probe.__code__.co_firstlineno + len(source_lines))
                         if linecache.getline(secure_output_probe.__code__.co_filename, number).strip() == marker)
    scan = _LineScan((secure_output_probe.__code__.co_qualname, target_lineno, None), injected,
                     with_scope=False, monitor_code=secure_output_probe.__code__, output_dir=target)
    scan.created_output_identity = (metadata.st_dev, metadata.st_ino)
    assert scan.secure_proven is False
    assert scan.run(secure_output_probe) is True
    assert scan.injected and caught == [injected]
    assert _scan_secured_at_injection(scan) is True
    assert scan.secure_output_returned is True


@_settrace_only
@_monitoring_only
def test_r15_02_double_scan_keeps_independent_security_observer_after_last_injection(tmp_path, monkeypatch):
    """雙注入入口即使第二次 S 停用 trace，仍保有獨立 SECURED 證據供 I8 判斷。"""
    record_dir = tmp_path / "record"
    record_dir.mkdir()
    key_k = _r15_record_outer_target(record_dir, monkeypatch, "run.output_inventory")
    handlers = [item for item in _baseexception_handlers()
                if item["qualname"].endswith(".guard")]
    assert handlers
    handler = handlers[0]
    (tmp_path / "entry").mkdir()
    entry, _ = _hscan_run(tmp_path / "entry", monkeypatch, "all-pass", handler, key_k)
    key_s = next(key for key in entry.window_keys
                 if key[0] == handler["qualname"] and "_emit_exception(state, point, exc" in _line_text(key[1]))
    observed = {}

    def no_report_substitute(flags, _outcome, out_dir):
        observed["secured"] = flags["secured_observed"]
        flags["report_attempts"].clear()
        (out_dir / "ab-report.json").unlink(missing_ok=True)

    (tmp_path / "double").mkdir()
    scan, violations = _hscan_run(
        tmp_path / "double", monkeypatch, "all-pass", handler, key_k,
        key_s=key_s, before_judge=no_report_substitute,
    )
    assert scan.injected_s
    assert observed.get("secured") is True
    assert any(item.startswith("8:") for item in violations), violations
    assert not any(item.startswith("9:未補做") for item in violations), violations


@_monitoring_only
def test_r15_02_monitoring_observer_captures_secure_output_return(tmp_path, monkeypatch):
    """PY_RETURN 是與 settrace 獨立的安全證明觀察事件。"""
    env = _env(tmp_path)
    flags = {}
    _scan_capture_created_output(monkeypatch, tmp_path, flags)
    scan = _LineScan(output_dir=tmp_path / "out")
    scan.run(lambda: _run(tmp_path, env))
    scan.created_output_identity = flags["created_output_identity"]
    assert _scan_secured_at_injection(scan) is True
    assert scan.secure_proven


def test_r17_01_i10_reports_each_missing_saved_violation(tmp_path):
    """I10 必須逐筆核對報告；只漏掉 cleanup 事件仍要回報。"""
    injected = KeyboardInterrupt("I10 missing one event")
    inventory = {
        "point": "run.output_inventory", "round": None, "side": None, "attempt": 1,
        "kind": "value", "verdict": "INFRA_ERROR", "reason_code": "HARNESS_SUITE_INFRA_ERROR",
        "content_kind": "inventory", "content": {"files": ()},
    }
    cleanup = {
        "point": "side.cleanup_result", "round": 1, "side": "A", "attempt": 1,
        "kind": "value", "verdict": "INFRA_ERROR", "reason_code": "HARNESS_RELEASE_UNCONFIRMED",
        "content_kind": "cleanup", "content": ("run dir cleanup failed",),
    }
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    report = _scan_report_sample(events=[_scan_report_event("run.output_inventory")], files=[])
    (out_dir / "ab-report.json").write_text(json.dumps(report), encoding="utf-8")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "report_attempts": {1}, "dependency_calls": [],
             "saved_return_violations": [inventory, cleanup]}
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir)
    assert violations == ["10:已保存的 side.cleanup_result 違規未保留"], violations


def test_r17_01_i10_requires_report_for_each_saved_violation(tmp_path):
    """沒有報告時，I10 對每一筆注入前已保存的違規都要回報。"""
    injected = KeyboardInterrupt("I10 missing report")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "report_attempts": {1}, "dependency_calls": [],
             "saved_return_violations": [{
                 "point": point, "round": round_number, "side": side, "attempt": 1,
                 "kind": "value", "verdict": "INFRA_ERROR", "reason_code": "HARNESS_SUITE_INFRA_ERROR",
                 "content_kind": "inventory", "content": {"files": ()},
             } for point, round_number, side in (
                 ("run.output_inventory", None, None), ("side.cleanup_result", 1, "A"),
             )]}
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir)
    assert violations == [
        "10:已保存的 run.output_inventory 違規未保留",
        "10:已保存的 side.cleanup_result 違規未保留",
    ], violations


@_settrace_only
def test_r17_01_scan_collects_inventory_and_completed_side_cleanup_at_record_finished_at(
    tmp_path, monkeypatch,
):
    """在 record_finished_at 入口注入 K 時，I10 同時取得列冊與已離堆疊的 A 側 cleanup。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "saved-return-violation")
    targets = [key for key in record.keys
               if key[0].endswith(".record_finished_at")
               and _line_text(key[1]).startswith('if ("primary_value" not in finished')]
    assert len(targets) == 2, (targets, record.keys)
    targets = [min(targets, key=lambda key: key[1])]
    observed = {}

    def capture(flags, _outcome, _out_dir):
        observed["saved"] = list(flags["saved_return_violations"])

    case_dir = tmp_path / "case"
    case_dir.mkdir()
    injected = KeyboardInterrupt("record_finished_at I10 sample")
    violations = _scan_inject(
        case_dir, monkeypatch, "saved-return-violation", targets[0], injected,
        before_judge=capture,
    )
    assert {(row["point"], row["round"], row["side"]) for row in observed["saved"]} == {
        ("run.output_inventory", None, None), ("side.cleanup_result", 1, "A"),
    }, observed
    assert not violations, violations


def test_r17_03_scan_skips_without_monitoring_api(tmp_path, monkeypatch):
    """沒有 sys.monitoring 時，掃描必須明確以證據不足 skip。"""
    monkeypatch.delattr(sys, "monitoring")
    with pytest.raises(pytest.skip.Exception, match="證據不足"):
        _scan_record(tmp_path / "record", monkeypatch, "all-pass")


def test_r17_03_scan_skips_when_monitoring_tool_ids_are_exhausted(tmp_path, monkeypatch):
    """sys.monitoring 工具 ID 用盡時，_scan_record 必須讓 skip 穿透。"""
    occupied = SimpleNamespace(get_tool=lambda _tool_id: "occupied")
    monkeypatch.setattr(sys, "monitoring", occupied, raising=False)
    with pytest.raises(pytest.skip.Exception, match="證據不足"):
        _scan_record(tmp_path / "record", monkeypatch, "all-pass")


@pytest.mark.parametrize(
    ("source", "sample"),
    [
        ("""def outer():\n    value = 0\n    def mark():\n        nonlocal value\n        value = 1\n    (mark(), mark())\n""", "nonlocal"),
        ("""def run(progress):\n    def mark():\n        progress.value = progress.value\n    (mark(), mark())\n""", "attribute"),
        ("""def run(progress):\n    def mark():\n        progress['value'] = progress['value']\n    (mark(), mark())\n""", "subscript"),
        ("""def run(progress):\n    def mark():\n        progress.value += 1\n    (mark(), mark())\n""", "augmented assignment"),
        ("""def run(iterator):\n    pair = (next(iterator), next(iterator))\n""", "iterator advancement"),
        ("""def stage_cleanup(progress):\n    def mark():\n        progress.cleanup_entered = progress.cleanup_entered\n    (mark(), mark())\n""", "terra nested attribute assignment"),
    ],
    ids=["nonlocal", "attribute", "subscript", "augmented-assignment", "double-next", "terra-repro"],
)
def test_r17_02_purity_rejects_unproven_state_changes(source, sample):
    """純度分析對每種不可證明為區域純操作的重複狀態改變都回報違規。"""
    violations, _allowed = _side_effect_chaining_violations(ast.parse(source), source)
    assert violations, (sample, violations)


@_settrace_only
@pytest.mark.parametrize("inventory_error", [False, True], ids=["complete", "incomplete"])
@pytest.mark.parametrize("exception_type", [KeyboardInterrupt, SystemExit], ids=["K", "S"])
def test_r17_04_interrupted_inventory_preserves_saved_files_at_every_recording_line(
    tmp_path, monkeypatch, inventory_error, exception_type,
):
    """record_inventory 每個敘述收到 K/S 後，都保留已保存附件路徑與 hash。"""
    saved = {}

    def configured_scenario(path, patch):
        return _scan_scenario_saved_return_violation(
            path, patch, inventory_error=inventory_error,
            inventory_files=[{"path": "r1-A/report/saved-probe.json",
                              "sha256": "a" * 64}],
            on_inventory=lambda files: saved.update(files=list(files)),
        )

    monkeypatch.setitem(_SCAN_SCENARIOS, "saved-return-violation", configured_scenario)
    (function, first_line, last_line, _candidate_first, _candidate_last,
     journal_commit, journal_after_commit) = _record_inventory_source_window()
    record = _scan_record(tmp_path / "record", monkeypatch, "saved-return-violation",
                          accept=_inside_record_inventory)
    targets = [key for key in record.keys
               if key[0] == "run_ab.<locals>.record_inventory"
               and first_line <= key[1] <= last_line]
    targets.extend(key for key in record.keys
                   if key[0] == "_EventJournal.emit"
                   and key[1] in {journal_commit, journal_after_commit})
    assert targets, (function.name, first_line, last_line, record.keys)
    expected_files = saved["files"]
    assert all({"path", "sha256"} <= set(item) for item in expected_files), expected_files

    failures = []
    for index, target in enumerate(targets):
        cell = tmp_path / f"{exception_type.__name__}-{index}"
        cell.mkdir(parents=True)
        injected = exception_type(f"saved inventory files at {target[0]}:{target[1]}")
        violations = _scan_inject(
            cell, monkeypatch, "saved-return-violation", target, injected,
            accept=_inside_record_inventory,
        )
        expected_files = saved["files"]
        report_path = cell / "out" / "ab-report.json"
        if not report_path.is_file():
            failures.append((target, "報告不存在", violations))
            continue
        report = json.loads(report_path.read_text(encoding="utf-8"))
        if report.get("files") != expected_files:
            failures.append((target, "報告 files 與已保存附件不同",
                             len(report.get("files", ())), len(expected_files)))
        observations = [event for event in report.get("events", ())
                        if event.get("point") == "run.output_inventory"
                        and event.get("verdict") == "INFRA_ERROR"]
        if inventory_error and len(observations) != 1:
            failures.append((target, "列冊觀察事件非恰一筆", observations))
        if not inventory_error and observations:
            failures.append((target, "完整列冊多出觀察違規事件", observations))
        incomplete = [event for event in report.get("events", ())
                      if event.get("point") == "run.output_inventory_incomplete"
                      and event.get("kind") == "derived"]
        if len(incomplete) != 1:
            failures.append((target, "derived incomplete 非恰一筆", incomplete))
        inventory_sequence = [event.get("point") for event in report.get("events", ())
                              if event.get("point") in {
                                  "run.output_inventory", "run.output_inventory_incomplete",
                              } and event.get("kind") in {"value", "derived"}]
        expected_sequence = (["run.output_inventory", "run.output_inventory_incomplete"]
                             if inventory_error else ["run.output_inventory_incomplete"])
        if inventory_sequence != expected_sequence:
            failures.append((target, "列冊相關事件序列改變", inventory_sequence, expected_sequence))
        if incomplete:
            cause = next((event for event in report.get("events", ())
                          if event.get("seq") == incomplete[0].get("cause_seq")), None)
            if cause is None or cause.get("exception_type") != exception_type.__name__:
                failures.append((target, "derived incomplete cause 改變", incomplete[0], cause))
        if report.get("verdict") == "PASS":
            failures.append((target, "最終為 PASS"))
        if violations:
            failures.append((target, "全域不變式違反", violations))
    assert not failures, f"record_inventory 附件保存逐行注入失敗（{len(targets)} 個位置）：{failures}"


def _scan_registered_observation_names(source):
    return _scan_seam_registry_problems(source)


def test_r17_a09_secure_output_return_uses_monitoring_and_physical_evidence(tmp_path, monkeypatch):
    """在真實安全條件後、return 前注入 K，兩種獨立證據都成立才要求報告。"""
    record = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    target = _scan_seam_value("qualname.secure_output")
    keys = [key for key in record.keys if key[0] == target and _line_text(key[1]) == "return output_secured"]
    assert len(keys) == 1, keys
    cell = tmp_path / "return-cell"
    cell.mkdir()
    injected = KeyboardInterrupt("A09 after secure condition")
    sampled = {}

    def capture(flags, _outcome, _out_dir):
        sampled.update({key: flags.get(key) for key in (
            "secure_proof_expected_at_injection", "proof_observed_at_injection",
            "physical_output_verified_at_injection", "secured_at_injection",
        )})

    violations = _scan_inject(cell, monkeypatch, "all-pass", keys[0], injected, before_judge=capture,
                              record=record)
    assert sampled == {
        "secure_proof_expected_at_injection": True,
        "proof_observed_at_injection": True,
        "physical_output_verified_at_injection": True,
        "secured_at_injection": True,
    }, sampled
    assert violations == [], violations


def test_r17_a09_physical_output_check_is_required_for_i8(tmp_path):
    """實體目錄身分不符時只能回報 A09；不可憑產品安全敘述放行 I8。"""
    output = tmp_path / "out"
    output.mkdir(mode=0o700)
    metadata = os.lstat(output)
    flags = {
        "verified_fail": False, "replace_succeeded": False,
        "created_output_identity": (metadata.st_dev, metadata.st_ino + 1),
        "return_redos": [], "return_attempts": [], "saved_return_violations": [],
    }
    scan = SimpleNamespace(
        created_output_identity=None, output_dir=output, proof_statement_observed=True,
        secure_output_returned=False, physical_output_verified=False,
        proof_expected_at_injection=True, injection_frame=None,
    )
    _scan_capture_injection_facts(flags, scan, {})
    injected = KeyboardInterrupt("A09 physical identity mismatch")
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, output)
    assert violations == ["A09:證據不足：實體輸出檢查未通過"], violations


def _scan_monitor_lifecycle_probe():
    first_point = 1
    last_point = 2
    return first_point + last_point


def _scan_function_line(code, marker):
    lines = linecache.getlines(code.co_filename)
    _first, last = _code_span(code)
    matches = [number for number, line in enumerate(lines, 1)
               if code.co_firstlineno <= number <= last and marker in line]
    assert len(matches) == 1, (marker, matches)
    return matches[0]


@_monitoring_only
@_settrace_only
@pytest.mark.parametrize("stage", ["installed", "first-injection", "last-injection"])
def test_r17_a10_each_injection_requires_a_live_monitoring_heartbeat(stage):
    """安裝後、第一次注入後及最後注入後停用 local events 都必須回報證據不足。"""
    code = _scan_monitor_lifecycle_probe.__code__
    marker = "last_point = 2" if stage == "last-injection" else "first_point = 1"
    key = (code.co_qualname, _scan_function_line(code, marker), None)
    injected = KeyboardInterrupt(f"A10 {stage}")
    scan = _LineScan(key, injected, with_scope=False, monitor_code=code)

    def disable_heartbeat(monitoring, tool_id):
        monitoring.set_local_events(tool_id, _scan_monitor_heartbeat_probe.__code__, 0)

    if stage == "installed":
        scan.after_monitor_install = lambda monitoring, tool_id, *_events: disable_heartbeat(monitoring, tool_id)
    else:
        scan.on_inject = lambda: disable_heartbeat(sys.monitoring, scan.monitoring_tool_id)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        scan.run(_scan_monitor_lifecycle_probe)
    assert excinfo.value is injected
    assert _scan_heartbeat_violations(scan) == ["A10:證據不足：監測失效"]


@_monitoring_only
def test_r17_a10_heartbeat_remains_live_after_second_injection():
    """第二次注入後仍須收到與產品狀態無關的 monitoring 心跳。"""
    scan = _LineScan()
    scan.injected_s = True
    scan.run(lambda: None)
    assert scan.monitor_heartbeat_events == 1
    assert _scan_heartbeat_violations(scan) == []


@pytest.mark.parametrize("failure", ["register_callback", "set_local_events"])
def test_r17_a32_monitor_setup_failure_rolls_back_tool_id_and_fails(failure, monkeypatch):
    """監測設定中途失敗時傳出錯誤，已取得的工具 ID 必須可再次取得。"""
    class FakeMonitoring:
        class events:
            INSTRUCTION = 1
            PY_RETURN = 2

        def __init__(self):
            self.owner = None
            self.failed = False

        def get_tool(self, _tool_id):
            return self.owner

        def use_tool_id(self, _tool_id, owner):
            self.owner = owner

        def register_callback(self, _tool_id, _event, callback):
            if failure == "register_callback" and callback is not None and not self.failed:
                self.failed = True
                raise RuntimeError("register callback setup failed")

        def set_local_events(self, _tool_id, _code, events):
            if failure == "set_local_events" and events and not self.failed:
                self.failed = True
                raise RuntimeError("local events setup failed")

        def free_tool_id(self, _tool_id):
            self.owner = None

    fake = FakeMonitoring()
    monkeypatch.setattr(sys, "monitoring", fake, raising=False)
    scan = _LineScan()
    with pytest.raises(RuntimeError, match="setup failed"):
        scan.run(lambda: None)
    assert fake.get_tool(scan.monitoring_tool_id) is None


def test_r17_a18_missing_capture_after_state_exists_fails_only_a18():
    """注入堆疊已進入 run_ab 且有 state 時，缺 journal／依賴觀察不得視為空集合。"""
    state_frame = SimpleNamespace(
        f_code=SimpleNamespace(co_qualname=_scan_seam_value("qualname.run_ab")),
        f_locals={_scan_seam_value("local.state"): object()}, f_back=None,
    )
    scan = SimpleNamespace(injection_frame=state_frame)
    flags = {
        "state_expected_at_injection": _scan_state_exists_at_injection(scan),
        "state_capture_installed": False, "dependency_capture_installed": False,
        "dependency_calls": [], "cleaned": [], "instances": [],
        "renamed_at_injection": False, "secured_at_injection": False,
    }
    injected = KeyboardInterrupt("A18 missing observer capture")
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, Path("missing"))
    assert violations == ["A18:證據不足：state、journal 或依賴呼叫紀錄缺失"], violations


@_settrace_only
def test_r17_a19_record_observer_assertion_propagates(tmp_path, monkeypatch):
    """記錄中途 observer 的 AssertionError 必須直接使記錄失敗，不能用部分鍵集續跑。"""
    def broken_observer(_self, _frame, _event, _arg):
        raise AssertionError("observer record failure")

    monkeypatch.setattr(_LineScan, "_local", broken_observer)
    with pytest.raises(AssertionError, match="observer record failure"):
        _scan_record(tmp_path / "record", monkeypatch, "all-pass")


def test_r17_a29_full_scan_empty_keys_fail():
    """縮小鍵集呼叫同一全量證據判斷器時，空 K／S 鍵集必須只有 A29。"""
    assert _scan_full_scan_evidence([], [("probe", 1, None)], 0, 1) == [
        "A29:證據不足：全量 K／S 鍵集必須非空",
    ]


def test_r17_a11_double_injection_accumulates_each_verified_sample(tmp_path):
    """K 前未核實、S 前核實時以 OR 保存兩次事實，降級報告只觸發 I3。"""
    output = tmp_path / "out"
    output.mkdir(mode=0o700)
    metadata = os.lstat(output)
    injected = KeyboardInterrupt("A11 double injection")
    flags = {
        "verified_fail": False, "replace_succeeded": False,
        "created_output_identity": (metadata.st_dev, metadata.st_ino),
        "return_redos": [], "return_attempts": [], "saved_return_violations": [],
    }
    captured = {}
    first = SimpleNamespace(
        injection_frame=None, created_output_identity=None, output_dir=output,
        proof_statement_observed=False, secure_output_returned=False,
        physical_output_verified=False, proof_expected_at_injection=False,
    )
    _scan_capture_injection_facts(flags, first, captured)
    flags["verified_fail"] = True
    flags["replace_succeeded"] = True
    second = SimpleNamespace(
        injection_frame=None, created_output_identity=None, output_dir=output,
        proof_statement_observed=True, secure_output_returned=False,
        physical_output_verified=False, proof_expected_at_injection=False,
    )
    _scan_capture_injection_facts(flags, second, captured)
    report = _scan_report_sample(verdict="ABORTED")
    (output / "ab-report.json").write_text(json.dumps(report), encoding="utf-8")
    assert flags["fail_at_injection"] is True
    # 第一次注入在 rename 前、第二次在 rename 後：以第一次為準，不豁免 I6（R18-06）。
    assert flags["renamed_at_injection"] is False
    assert flags["secured_at_injection"] is True
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, output)
    assert violations == ["3:已核實 FAIL 在報告中不是 FAIL"], violations
    (output / "ab-report.json").write_text(json.dumps(_scan_report_sample(verdict="PASS")), encoding="utf-8")
    pass_violations = _scan_violations({"raised": injected}, injected, flags, [], {}, output)
    assert any(item.startswith("6:") for item in pass_violations), pass_violations


@pytest.mark.parametrize(
    ("side", "round_number", "finding"),
    [("a", 1, {"safety_violations": ["verified safety"], "failures": []}),
     ("b", 2, {"safety_violations": [], "failures": [{"case": "verified"}]})],
    ids=["A-side", "second-round"],
)
def test_r17_a12_verified_fail_observer_covers_actual_side_and_round(
    tmp_path, monkeypatch, side, round_number, finding,
):
    """FAIL 觀察依實際輪側身分，不限於 B 側或第一輪。"""
    flags = {"verified_fail": False}
    captured = {"state": SimpleNamespace(sides={
        (round_number, side.upper()): SimpleNamespace(identity_verified=True),
    })}
    monkeypatch.setattr(ab_diff, "collect_side_findings", lambda *_args, **_kwargs: finding)
    _scan_install_fail_flags(monkeypatch, flags, captured)
    ab_diff.collect_side_findings(Path("unused"), side=side, round=round_number, required_case_ids={"x"})
    assert flags["verified_fail"] is True
    injected = KeyboardInterrupt("A12 verified source")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    (out_dir / "ab-report.json").write_text(json.dumps(_scan_report_sample()), encoding="utf-8")
    flags.update({"fail_at_injection": flags["verified_fail"], "cleaned": [], "instances": [],
                  "renamed_at_injection": True, "secured_at_injection": False})
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir)
    assert violations == ["3:已核實 FAIL 在報告中不是 FAIL"], violations


def test_r17_a13_commit_pairing_uses_event_identity_and_full_source_key(tmp_path):
    """未提交預呼叫與不同來源的同 seq／point／kind 真提交不可互相配對。"""
    source_a = ("safety", "token-A", 1, "r1-A/report")
    source_b = ("safety", "token-B", 1, "r1-B/report")
    uncommitted = {"seq": 7, "point": "side.collect_findings", "kind": "finding",
                   "verdict": "FAIL", "_source_key": source_a}
    committed = {"seq": 7, "point": "side.collect_findings", "kind": "finding",
                 "verdict": "FAIL", "_source_key": source_b}
    duplicate = {"seq": 8, "point": "side.collect_findings", "kind": "finding_backfill",
                 "verdict": "FAIL", "_source_key": source_b}
    calls = [(uncommitted, "side.collect_findings", "finding", None, source_a),
             (committed, "side.collect_findings", "finding", None, source_b),
             (duplicate, "side.collect_findings", "finding_backfill", None, source_b)]
    matches = _committed(calls, [committed, duplicate])
    assert list(matches.values()) == [
        (committed, None, source_b), (duplicate, None, source_b),
    ], matches
    injected = KeyboardInterrupt("A13 collision")
    captured = {"state": SimpleNamespace(journal=SimpleNamespace(events=[committed, duplicate]))}
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "dependency_calls": []}
    violations = _scan_violations({"raised": injected}, injected, flags, calls, captured, tmp_path)
    assert violations == ["4:同一來源重複 FAIL 事件"], violations


@pytest.mark.parametrize("broken", ["null-verdict", "missing-required-field"])
def test_r17_a14_parseable_incomplete_report_fails_only_i5(tmp_path, broken):
    """合法 JSON 中 null verdict 或缺產品必要欄位都只違反 I5。"""
    report = _scan_report_sample()
    if broken == "null-verdict":
        report["verdict"] = None
    else:
        report.pop("dut")
    (tmp_path / "ab-report.json").write_text(json.dumps(report), encoding="utf-8")
    injected = KeyboardInterrupt("A14 malformed report schema")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "dependency_calls": []}
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, tmp_path)
    assert violations == ["5:報告欄位、值域或型別不完整"], violations


def test_r17_a15_replace_success_is_observed_before_atomic_wrapper_returns(tmp_path, monkeypatch):
    """真實 replace 成功後、包裝返回前注入，以及 replace 前注入，各自依 I6 正確判斷。"""
    from tools.stage3 import jsonio

    injected_after = KeyboardInterrupt("A15 after replace")
    after_root = tmp_path / "after"
    with monkeypatch.context() as patch:
        _env, after_flags, after_calls, after_captured = _scan_prepare(after_root, patch, "all-pass")
        after_out = after_root / "out"
        after_out.mkdir(mode=0o700)
        target = after_out / "ab-report.json"
        scan = SimpleNamespace(
            injection_frame=None, created_output_identity=None, output_dir=after_out,
            proof_statement_observed=False, secure_output_returned=False,
            physical_output_verified=False, proof_expected_at_injection=False,
        )

        def interrupt_inside_replace(_source, _target):
            scan.injected = True
            _scan_capture_injection_facts(after_flags, scan, after_captured)
            raise injected_after

        after_flags["replace_hook"] = interrupt_inside_replace
        with pytest.raises(KeyboardInterrupt) as after_error:
            jsonio.atomic_write_text(target, json.dumps(_scan_report_sample(verdict="PASS")))
        assert after_error.value is injected_after
        assert target.is_file()
        assert after_flags["successful_replacements"] == [None]
        assert after_flags["renamed_at_injection"] is True
        assert after_flags["renamed"] is False
        after_violations = _scan_violations(
            {"raised": injected_after}, injected_after, after_flags, after_calls, after_captured, after_out,
        )
        assert after_violations == [], after_violations

    injected_before = KeyboardInterrupt("A15 before replace")
    before_root = tmp_path / "before"
    with monkeypatch.context() as patch:
        _env, before_flags, before_calls, before_captured = _scan_prepare(before_root, patch, "all-pass")
        before_out = before_root / "out"
        before_out.mkdir(mode=0o700)
        target = before_out / "ab-report.json"
        target.write_text(json.dumps(_scan_report_sample(verdict="PASS")), encoding="utf-8")

        def interrupt_before_replace(*_args):
            raise injected_before

        patch.setattr(jsonio.os, "replace", interrupt_before_replace)
        with pytest.raises(KeyboardInterrupt) as before_error:
            jsonio.atomic_write_text(target, "replacement")
        assert before_error.value is injected_before
        before_scan = SimpleNamespace(
            injection_frame=None, created_output_identity=None, output_dir=before_out,
            proof_statement_observed=False, secure_output_returned=False,
            physical_output_verified=False, proof_expected_at_injection=False,
        )
        _scan_capture_injection_facts(before_flags, before_scan, before_captured)
        assert before_flags["renamed_at_injection"] is False
        before_violations = _scan_violations(
            {"raised": injected_before}, injected_before, before_flags, before_calls, before_captured, before_out,
        )
        assert before_violations == ["6:rename 前的中斷留下 PASS 報告"], before_violations


def test_r17_a16_two_report_attempts_need_two_recorded_failures(tmp_path):
    """兩次嘗試都進入但第二次成功時，無報告必須只違反 I8。"""
    injected = KeyboardInterrupt("A16 second write did not fail")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": True, "report_attempts": {1, 2},
             "report_attempt_results": {1: False, 2: True}, "dependency_calls": []}
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, tmp_path)
    assert violations == ["8:SECURED 後未嘗試報告"], violations


def test_r17_a17_saved_cleanup_requires_matching_value_event_and_attempt(tmp_path):
    """同鍵 derived 事件不能取代保存的 cleanup value 事件，attempt 亦須相同。"""
    saved = {
        "point": "side.cleanup_result", "round": 1, "side": "A", "attempt": 1,
        "kind": "value", "verdict": "INFRA_ERROR", "reason_code": "HARNESS_RELEASE_UNCONFIRMED",
        "content_kind": "cleanup", "content": ("run dir cleanup failed",),
    }
    report = _scan_report_sample(
        events=[_scan_report_event("side.cleanup_result", kind="derived", attempt=2,
                                   round=1, side="A", reason_code="HARNESS_RELEASE_UNCONFIRMED")],
        sides=[{"round": 1, "label": "A", "cleanup_violations": ["run dir cleanup failed"]}],
    )
    (tmp_path / "ab-report.json").write_text(json.dumps(report), encoding="utf-8")
    injected = KeyboardInterrupt("A17 wrong cleanup event")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True,
             "secured_at_injection": False, "saved_return_violations": [saved], "dependency_calls": []}
    violations = _scan_violations({"raised": injected}, injected, flags, [], {}, tmp_path)
    assert violations == ["10:已保存的 side.cleanup_result 違規未保留"], violations


def test_r17_a34_observation_name_registry_covers_product_ast_and_rejects_rename():
    """登錄內名稱在產品 AST 存在；產品局部改名與外層呼叫錨點改寫都要指出缺項。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    assert _scan_registered_observation_names(source) == []
    renamed = source.replace("inventory_outcome", "inventory_renamed")
    problems = _scan_registered_observation_names(renamed)
    assert any("local.inventory_outcome" in problem for problem in problems), problems


def test_r17_a33_outer_inventory_anchor_is_registered_and_unique():
    """第 9 條外層呼叫文字錨點必須在指定產品函式內恰好一次。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    anchor = _scan_seam_value("anchor.inventory_call")
    assert source.count(anchor) == 1
    rewritten = source.replace(anchor, anchor.replace("inventory,", "inventory_result,"), 1)
    assert any("anchor.inventory_call" in problem
               for problem in _scan_registered_observation_names(rewritten))



_R17_ALL_PASS_RECORD = {}


def _r17_all_pass_record(tmp_path, monkeypatch):
    """all-pass 的記錄只由產品原始碼決定，補修用的專屬格共用同一份（只存鍵，不留 frame）。"""
    if "record" not in _R17_ALL_PASS_RECORD:
        _R17_ALL_PASS_RECORD["record"] = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    return _R17_ALL_PASS_RECORD["record"]


def _r17_cell_keys(record, qualname, text):
    return [key for key in record.keys if key[0] == qualname and _line_text(key[1]) == text]


def _r17_inject_all_pass(tmp_path, monkeypatch, record, key, label, *, before_run=None):
    """在 all-pass 的單一鍵注入 K；回傳 (違反, 注入時旗標, 報告是否存在)。"""
    cell = tmp_path / label
    cell.mkdir()
    seen = {}

    def capture(flags, _outcome, out_dir):
        seen.update({name: flags.get(name) for name in (
            "secure_proof_expected_at_injection", "proof_observed_at_injection", "secured_at_injection",
            "secured_observed", "report_attempts", "report_attempt_results",
        )})
        seen["report_exists"] = (out_dir / "ab-report.json").exists()

    violations = _scan_inject(cell, monkeypatch, "all-pass", key, KeyboardInterrupt(f"r17 {label}"),
                              before_judge=capture, before_run=before_run, record=record)
    return violations, seen


@_monitoring_only
@_settrace_only
def test_r17_a09_proof_is_observed_at_its_own_store_instruction(tmp_path, monkeypatch):
    """修誤判一：證明完成以證明敘述自己的儲存指令為觀察點，不用匯合點。

    all-pass 單注入 K：746（allocated）、761（secured）與 770～776（證明敘述本身）不得回報 I8，
    且 secured_observed 為 False；785（if not output_secured）時證明已觀察、報告存在、無違反。
    反向樣本：把觀察點改回儲存指令的下一條（匯合點），746 的專屬格必須回報 I8。
    """
    record = _r17_all_pass_record(tmp_path, monkeypatch)
    target = _scan_seam_value("qualname.secure_output")
    before_proof = [
        ("allocated", _r17_cell_keys(record, target, "allocated = output.lstat()")),
        ("secured", _r17_cell_keys(record, target, "secured = output.lstat()")),
        ("statement", _r17_cell_keys(record, target, "output_secured = (")),
        ("last-line", _r17_cell_keys(record, target, "secured.st_uid == os.geteuid() and stat.S_IMODE(secured.st_mode) == 0o700")),
    ]
    for label, keys in before_proof:
        assert len(keys) == 1, (label, keys)
        violations, seen = _r17_inject_all_pass(tmp_path, monkeypatch, record, keys[0], label)
        assert violations == [], (label, violations)
        assert seen["secured_observed"] is False and seen["secured_at_injection"] is False, (label, seen)
        assert seen["report_exists"] is False, (label, seen)
    after = _r17_cell_keys(record, target, "if not output_secured:")
    assert len(after) == 1, after
    violations, seen = _r17_inject_all_pass(tmp_path, monkeypatch, record, after[0], "condition")
    assert violations == [], violations
    assert seen["secure_proof_expected_at_injection"] is True and seen["proof_observed_at_injection"] is True, seen
    assert seen["secured_at_injection"] is True and seen["report_exists"] is True, seen

    secure_code = _nested_code(ab_runner.run_ab.__code__, _scan_seam_value("qualname.secure_output"))
    instructions = {item.offset: item for item in dis.get_instructions(secure_code)}
    store = instructions[_scan_secure_proof_store_offset(secure_code)]
    assert store.opname in {"STORE_FAST", "STORE_DEREF"} and store.argval == _scan_seam_value("local.output_secured")

    real_offset = _scan_secure_proof_store_offset

    def join_point_offset(code):
        ordered = list(dis.get_instructions(code))
        index = next(i for i, item in enumerate(ordered) if item.offset == real_offset(code))
        return ordered[index + 1].offset

    monkeypatch.setitem(globals(), "_scan_secure_proof_store_offset", join_point_offset)
    violations, seen = _r17_inject_all_pass(tmp_path, monkeypatch, record, before_proof[0][1][0], "join-point")
    assert violations == ["8:SECURED 後未嘗試報告"], violations


@_monitoring_only
@_settrace_only
def test_r17_a09_expected_proof_comes_from_record_and_detects_dead_observer(tmp_path, monkeypatch):
    """修誤判二：注入格的「應已看到證明」取記錄階段該鍵的值；記錄後觀察器失效時同一格回報 A09。"""
    record = _r17_all_pass_record(tmp_path, monkeypatch)
    target = _scan_seam_value("qualname.secure_output")
    keys = _r17_cell_keys(record, target, "if not output_secured:")
    assert len(keys) == 1, keys
    assert record.proof_at_key[keys[0]] is True
    assert record.proof_at_key[_r17_cell_keys(record, target, "allocated = output.lstat()")[0]] is False

    def kill_instruction_observer(_flags, scan, _captured):
        def install(monitoring, tool_id, instruction_event, _return_event):
            monitoring.register_callback(tool_id, instruction_event, lambda _code, _offset: None)

        scan.after_monitor_install = install

    violations, seen = _r17_inject_all_pass(tmp_path, monkeypatch, record, keys[0], "dead-observer",
                                            before_run=kill_instruction_observer)
    assert violations == ["A09:證據不足：安全條件敘述未觀察"], violations
    assert seen["secure_proof_expected_at_injection"] is True and seen["proof_observed_at_injection"] is False


@_settrace_only
def test_r17_a16_add_side_interrupt_leaves_reportable_state(tmp_path, monkeypatch):
    """產品缺口：側別登錄只剩單一敘述更新；在 add_side 的儲存行注入 K（A、B 兩側）後報告存在、無違反。"""
    record = _r17_all_pass_record(tmp_path, monkeypatch)
    keys = _r17_cell_keys(record, "_RunState.add_side", "self.sides[key] = progress")
    assert [key[2][1] for key in keys] == ["A", "B"], keys
    for key in keys:
        violations, seen = _r17_inject_all_pass(tmp_path, monkeypatch, record, key, f"add-side-{key[2][1]}")
        assert seen["report_exists"] is True, (key, seen)
        assert violations == [], (key, violations)


def test_r17_a16_report_attempt_outcome_is_observed_per_stage_not_by_write_only(tmp_path, monkeypatch):
    """修誤判三：每次嘗試以「是否有例外逸出任一階段」獨立判定。

    1. 兩次嘗試都在組裝階段拋例外、沒有報告：兩次都記為失敗，I8 不回報；
    2. 第 1 次寫入失敗、第 2 次靜默略過寫入（沒有例外、沒有報告）：第 2 次沒有失敗紀錄，I8 回報。
    """
    from tools.stage3 import jsonio

    outcomes = {}
    for label in ("assembly", "silent-skip"):
        cell = tmp_path / label
        cell.mkdir()
        with monkeypatch.context() as patch:
            env, flags, calls, captured = _scan_prepare(cell, patch, "all-pass")
            if label == "assembly":
                def failing_build(*_args, **_kwargs):
                    raise OSError("assembly failed")

                patch.setattr(ab_runner, "_build_report", failing_build)
            else:
                def skipping_write(*_args, **_kwargs):
                    context = ab_runner._EVENT_CONTEXT.get()
                    if context[3] == 1:
                        raise OSError("first write failed")
                    return None

                patch.setattr(jsonio, "atomic_write_text", skipping_write)
            try:
                _run(cell, env)
            except BaseException:  # noqa: BLE001 - 只取觀察到的嘗試結果
                pass
            _scan_remove_leaked_run_dirs(flags["instances"])
        assert not (cell / "out" / "ab-report.json").exists()
        flags.update({"secured_at_injection": True, "renamed_at_injection": True})
        injected = KeyboardInterrupt(f"r17 {label}")
        outcomes[label] = (flags["report_attempt_results"], _scan_violations(
            {"raised": injected}, injected, flags, calls, captured, cell / "out"))
    assert outcomes["assembly"][0] == {1: False, 2: False}, outcomes["assembly"]
    assert outcomes["assembly"][1] == [], outcomes["assembly"]
    assert outcomes["silent-skip"][0] == {1: False}, outcomes["silent-skip"]
    assert outcomes["silent-skip"][1] == ["8:SECURED 後未嘗試報告"], outcomes["silent-skip"]




def _r17_scenario_secured_lstat_fails(tmp_path, monkeypatch):
    """第二次 lstat 失敗：安全條件敘述不會執行，但執行流仍會到達 ``if not output_secured:``。"""
    env = _env(tmp_path)
    output = tmp_path / "out"
    original = Path.lstat
    calls = []

    def lstat(path):
        if Path(path) == output:
            calls.append(path)
            if len(calls) == 2:
                raise OSError("secured lstat failed")
        return original(path)

    monkeypatch.setattr(Path, "lstat", lstat)
    return env


@_monitoring_only
@_settrace_only
def test_r17_a09_expected_proof_is_not_inferred_from_line_numbers(tmp_path, monkeypatch):
    """行號在證明敘述之後，但這條路徑沒有執行證明敘述：記錄階段的值為 False，注入格不得回報 A09。"""
    monkeypatch.setitem(_HSCAN_SCENARIOS, "r17-secured-lstat-fails", _r17_scenario_secured_lstat_fails)
    record = _scan_record(tmp_path / "record", monkeypatch, "r17-secured-lstat-fails")
    target = _scan_seam_value("qualname.secure_output")
    keys = _r17_cell_keys(record, target, "if not output_secured:")
    assert len(keys) == 1 and record.proof_at_key[keys[0]] is False, (keys, record.proof_at_key)
    cell = tmp_path / "cell"
    cell.mkdir()
    violations = _scan_inject(cell, monkeypatch, "r17-secured-lstat-fails", keys[0],
                              KeyboardInterrupt("r17 no proof statement"), record=record)
    assert violations == [], violations



def _r17a17_scenario_release_unconfirmed(tmp_path, monkeypatch):
    """A 側 round 1 的釋放核對正常返回「未釋放」：收尾段發 kind=value 的 side.release_result。"""
    env = _env(tmp_path)
    original = release_check.verify_released

    def unreleased(*args, **kwargs):
        result = original(*args, **kwargs)
        context = ab_runner._EVENT_CONTEXT.get()
        if context is not None and context[:3] == (1, "A", "side.verify_released"):
            return replace(result, released=False)
        return result

    monkeypatch.setattr(release_check, "verify_released", unreleased)
    return env


def _r17a17_scenario_tree_drift(tmp_path, monkeypatch):
    """A 側 round 1 收尾時 bundle 與 runtime 兩個 tree 摘要都與入場時不同：兩個 drift 事件、兩則同文 note。"""
    env = _env(tmp_path)
    for name, point in (("bundle_tree_sha256", "side.post_bundle_tree"),
                        ("runtime_tree_sha256", "side.post_runtime_tree")):
        original = getattr(ab_manifest, name)

        def drifted(*args, _original=original, _point=point, **kwargs):
            digest = _original(*args, **kwargs)
            context = ab_runner._EVENT_CONTEXT.get()
            if context is not None and context[:3] == (1, "A", _point):
                return "0" * 64
            return digest

        monkeypatch.setattr(ab_manifest, name, drifted)
    return env


def _r17a17_window(record, start, end):
    """事件提交之後、旗標設定之前的鍵：從提交後第一行（start）到設旗標那一行（end，含）的記錄順序。

    start、end 為 (函式 qualname 結尾, 去掉空白的原文)；只取 round 1、A 側的鍵，且 end 在 start 之後。"""
    keys = [key for key in record.keys if key[2] is not None and key[2][:2] == (1, "A")]

    def find(spec, after=-1):
        suffix, text = spec
        matches = [index for index, key in enumerate(keys)
                   if index > after and key[0].endswith(suffix) and _line_text(key[1]) == text]
        assert matches, (spec, after)
        return matches[0]

    first = find(end) if start is None else find(start)
    last = find(end, after=first - 1)
    return keys[first:last + 1]


_R17A17_COMMITTED_LINE = 'if side_progress is not None and stop in {"block_sides", "stop_run"}:'
_R17A17_OWED_PREFIX = "owed = _journal_count("


def _r17a17_plan_cleanup(key):
    """整檔時間：每個鍵都有 K；S 取段落自身（不含 `owed` 行）與 _emit_candidate 提交後第一行（共用的 abort 行同一份程式）。

    選格一律以原文判斷（R18-06），不依產品行號。"""
    text = _line_text(key[1])
    own = ("stage_cleanup_result" in key[0] and not text.startswith(_R17A17_OWED_PREFIX)
           or key[0] == "_emit_candidate" and text == _R17A17_COMMITTED_LINE)
    return ("K", "S") if own else ("K",)


def _r17a17_assert_plan_intent(window):
    """R18-06：選到的格就是原意——_emit_candidate 的「事件已提交、abort 未執行」那一行；cleanup 的 owed 行只打 K。"""
    committed = [key for key in window if key[0] == "_emit_candidate" and _line_text(key[1]) == _R17A17_COMMITTED_LINE]
    assert len(committed) >= 1, window
    assert all(_r17a17_plan_cleanup(key) == ("K", "S") for key in committed)
    owed = [key for key in window if "stage_cleanup_result" in key[0] and _line_text(key[1]).startswith(_R17A17_OWED_PREFIX)]
    assert owed and all(_r17a17_plan_cleanup(key) == ("K",) for key in owed), window


def _r17a17_check_cells(tmp_path, monkeypatch, scenario, window, point, kind, note, expected_notes,
                        *, minimum_cells, plan=lambda key: ("K", "S")):
    """每一格（K、S 各一）：該段事件恰好一筆（point、round 1、side A、attempt 1、kind）、側別 note
    恰好 expected_notes 則、無任何不變式違反。"""
    assert len(window) >= minimum_cells, window
    for index, key in enumerate(window):
        for name, exception in (("K", KeyboardInterrupt("r17a17")), ("S", SystemExit(7))):
            if name not in plan(key):
                continue
            case = tmp_path / f"{scenario}-{index}-{name}"
            case.mkdir()
            seen = {}

            def capture(_flags, _outcome, out_dir, seen=seen):
                report = json.loads((out_dir / "ab-report.json").read_text(encoding="utf-8"))
                seen["events"] = [event for event in report["events"]
                                  if event["point"] == point and event["round"] == 1 and event["side"] == "A"
                                  and event["kind"] == kind]
                # 報告的 notes 會去重（SideResult 以 _unique 輸出），重複只看得到執行期的側別 notes。
                progress = next(item for item in seen["captured"]["state"].sides.values()
                                if item.round == 1 and item.label == "A")
                seen["notes"] = [item for item in progress.notes if item == note]

            def stash(_flags, _scan, captured, seen=seen):
                seen["captured"] = captured

            violations = _scan_inject(case, monkeypatch, scenario, key, exception, before_judge=capture,
                                      before_run=stash)
            shutil.rmtree(case, ignore_errors=True)
            label = (key, name)
            assert violations == [], (label, violations)
            assert [event["kind"] for event in seen["events"]] == [kind], (label, seen["events"])
            assert len(seen["notes"]) == expected_notes, (label, seen["notes"])


@_settrace_only
def test_r17_a17_cleanup_result_reentry_emits_once(tmp_path, monkeypatch):
    """起點產品缺口：stage_cleanup_result 在事件提交後、cleanup_recorded 之前被打斷，共同出口重入時
    以 journal 判斷已發出，不重發事件、不重複加入 note。"""
    monkeypatch.setitem(_SCAN_SCENARIOS, "saved-return-violation", _scan_scenario_saved_return_violation)
    record = _scan_record(tmp_path / "record", monkeypatch, "saved-return-violation")
    window = _r17a17_window(
        record, ("_emit_candidate", "if side_progress is not None and stop in {\"block_sides\", \"stop_run\"}:"),
        ("stage_cleanup_result", "progress.cleanup_recorded = True"),
    )
    _r17a17_assert_plan_intent(window)
    _r17a17_check_cells(tmp_path, monkeypatch, "saved-return-violation", window, "side.cleanup_result", "value",
                        "run dir cleanup failed", 1, minimum_cells=8, plan=_r17a17_plan_cleanup)


@_settrace_only
def test_r17_a17_release_result_reentry_emits_once(tmp_path, monkeypatch):
    """stage_release_result 的 value 事件（未釋放）在設旗標前被打斷，重入不重發事件、不重複 note。"""
    monkeypatch.setitem(_SCAN_SCENARIOS, "r17a17-release", _r17a17_scenario_release_unconfirmed)
    record = _scan_record(tmp_path / "record", monkeypatch, "r17a17-release")
    window = _r17a17_window(
        record, ("_emit_candidate", "if side_progress is not None and stop in {\"block_sides\", \"stop_run\"}:"),
        ("stage_release_result", "progress.release_result_recorded = True"),
    )
    # 整檔時間：共用函式（abort、_abort_owed_note）的行已由 cleanup 的專屬格逐行涵蓋，這裡只取
    # _emit_candidate 與段落自身的行，各以 K 注入一次。
    window = [key for key in window if key[0] == "_emit_candidate" or "stage_release_result" in key[0]]
    _r17a17_check_cells(tmp_path, monkeypatch, "r17a17-release", window, "side.release_result", "value",
                        "release unconfirmed", 1, minimum_cells=4, plan=lambda key: ("K",))


@_settrace_only
def test_r17_a17_release_observation_reentry_emits_once(tmp_path, monkeypatch):
    """回歸防護：已釋放的 side.release_result observation 在設旗標前被打斷，重入不重發。"""
    record = _r17_all_pass_record(tmp_path / "all-pass", monkeypatch)
    window = _r17a17_window(
        record, None, ("stage_release_result", "progress.release_result_recorded = True"),
    )
    assert len(window) == 1, window
    _r17a17_check_cells(tmp_path, monkeypatch, "all-pass", window, "side.release_result", "observation",
                        "release unconfirmed", 0, minimum_cells=1)


@_settrace_only
def test_r17_a17_post_tree_reentry_emits_once(tmp_path, monkeypatch):
    """回歸防護：tree 段的 drift 事件與 note 重入不重發；兩個 tree 都 drift 時 note 仍是兩則（各一）。"""
    monkeypatch.setitem(_SCAN_SCENARIOS, "r17a17-tree", _r17a17_scenario_tree_drift)
    record = _scan_record(tmp_path / "record", monkeypatch, "r17a17-tree")
    window = _r17a17_window(
        record, ("_emit_candidate", "if side_progress is not None and stop in {\"block_sides\", \"stop_run\"}:"),
        ("stage_record", "progress.post_tree_recorded[tree_point] = True"),
    )
    window = [key for key in window if (key[0] == "_emit_candidate" and _line_text(key[1]) == _R17A17_COMMITTED_LINE)
              or "stage_record" in key[0]]
    assert any(key[0] == "_emit_candidate" for key in window), window
    _r17a17_check_cells(tmp_path, monkeypatch, "r17a17-tree", window, "side.post_bundle_tree", "value",
                        "bundle tree changed during side", 2, minimum_cells=3, plan=lambda key: ("S",))


# ---------------------------------------------------------------------------------------------------
# 第 17 輪稽核 B 批：結構守門與純度判定（A-01～A-08、A-23、A-24）。
# 每條規則各有只違反它自己的反向樣本（及去掉該違反後必須綠的對照樣本），單點停用變異見 mutations.py 的 a17-NN-*。
# ---------------------------------------------------------------------------------------------------


def _purity_violations(source):
    violations, _allowed = _side_effect_chaining_violations(ast.parse(source), source)
    return violations


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("from tools.stage3 import dut_state\n\n\ndef run(progress):\n"
         "    progress.instance = progress.ownership_copy = created = dut_state.fresh_instance()\n", True),
        ("from tools.stage3 import dut_state\n\n\ndef run(progress):\n"
         "    progress.instance, progress.ownership_copy = dut_state.fresh_instance()\n", True),
        ("from tools.stage3 import dut_state\n\n\ndef run(progress):\n"
         "    progress.instance = created = dut_state.fresh_instance()\n", False),
        ("from tools.stage3 import dut_state\n\n\ndef run(progress):\n"
         "    progress.instance = dut_state.fresh_instance()\n", False),
    ],
    ids=["chained-two-state-fields", "unpacked-two-state-fields", "single-state-with-local-alias",
         "single-state-field"],
)
def test_r17_a01_atomic_capture_allows_exactly_one_state_location(source, expected):
    """A-01：原子結果擷取只准恰好一個狀態位置直接接收那一個依賴呼叫的返回值（可另加區域名稱目標）。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations
    if expected:
        assert all(operations.count("state store") == 2 for _owner, _line, _text, operations in violations)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("def run(it):\n    return (list(it), list(it))\n", True),
        ("def run(it):\n    return (sum(it), sum(it))\n", True),
        ("def run(it):\n    return (sorted(it), sorted(it))\n", True),
        ("def run(it):\n    return ('; '.join(it), '; '.join(it))\n", True),
        ("def run(it):\n    return (list(x for x in it), list(x for x in it))\n", True),
        ("def run(it):\n    items = [1, 2]\n    return (list(items), list(items))\n", False),
        ("def run():\n    return (list(x for x in [1, 2]), tuple([3, 4]), sorted({1, 2}))\n", False),
        ("def run():\n    items = dict(a=1)\n    return (sum(items), set(items))\n", False),
    ],
    ids=["list-iterator", "sum-iterator", "sorted-iterator", "join-iterator", "generator-over-iterator",
         "list-literal-binding", "literals-and-comprehension", "dict-constructor-binding"],
)
def test_r17_a02_consuming_builtins_need_a_proven_non_iterator_argument(source, expected):
    """A-02：會消耗 iterable 的 builtin 只有在每個 iterable 引數都證明不是外部 iterator 時才算純。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


def test_r17_a02_rebinding_removes_the_proof():
    """A-02：已證明為容器的名稱一旦被重綁，證明就失效。"""
    source = "def run(make):\n    items = [1]\n    items = make()\n    return (list(items), list(items))\n"
    assert _purity_violations(source)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("def outer(state):\n    def len(x):\n        state.append(x)\n    return (len(1), len(2))\n", True),
        ("def outer(state, make):\n    len = make(state)\n    return (len(1), len(2))\n", True),
        ("def outer(state):\n    return [len(x) for x in [1]] + [(len(2), len(3))]\n", False),
        ("def outer(state, x):\n    return (len(x), len(x))\n", False),
    ],
    ids=["nested-def-shadow", "assignment-shadow", "builtin-len-in-comprehension", "unshadowed-builtin"],
)
def test_r17_a03_whitelist_applies_only_to_names_that_resolve_to_builtins(source, expected):
    """A-03：先解析詞法綁定；名稱被 def／賦值遮蔽時，白名單不適用。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


def test_r17_a03_import_binding_shadows_builtin_whitelist():
    source = "from somewhere import sum\n\n\ndef run(items):\n    return (sum([1]), sum([2]))\n"
    assert _purity_violations(source)


_A04_COUNTER = (
    "class Counter:\n    def items(self):\n        STATE.append(1)\n        return []\n\n\n"
)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("def run(mapping_copy):\n    return (mapping_copy.items(), mapping_copy.items())\n", True),
        (_A04_COUNTER + "def run():\n    mapping_copy = Counter()\n    return (mapping_copy.items(), mapping_copy.items())\n", True),
        ("def run(mapping_copy: dict):\n    return (mapping_copy.items(), mapping_copy.items())\n", False),
        ("def run():\n    mapping_copy = {'a': 1}\n    return (mapping_copy.items(), mapping_copy.items())\n", False),
    ],
    ids=["unproven-parameter", "custom-object-with-same-method-name", "annotated-dict-parameter",
         "dict-literal-binding"],
)
def test_r17_a04_method_whitelist_requires_a_proven_receiver_type(source, expected):
    """A-04：方法白名單的接收者必須以 AST 解析到型別已證明的綁定。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


def test_r17_a04_every_whitelisted_method_receiver_is_proven_in_product():
    """A-04：表中每個項目在產品的每個呼叫處都有型別證明；失敗時訊息寫明是哪個項目。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    model = _PurityModel(ast.parse(source), source, module_loader=_purity_module_loader)
    failures = model.receiver_failures(_PURE_METHOD_RECEIVER_REASONS)
    assert not failures, [(entry, line, why) for entry, line, why in failures]


def test_r17_a04_receiver_failure_names_the_table_entry():
    source = "def run(value):\n    return value.items()\n"
    model = _PurityModel(ast.parse(source), source)
    failures = model.receiver_failures({("items", "value"): "sample"})
    assert [entry for entry, _line, _why in failures] == [("items", "value")], failures


_A05_PREAMBLE = "def mutate():\n    STATE.append(1)\n\n\n"


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        (_A05_PREAMBLE + "def outer():\n    def inner(x=mutate()):\n        return x\n    return inner\n\n\n"
         "def run():\n    return (outer(), outer())\n", True),
        (_A05_PREAMBLE + "def outer():\n    def inner(*, x=mutate()):\n        return x\n    return inner\n\n\n"
         "def run():\n    return (outer(), outer())\n", True),
        (_A05_PREAMBLE + "def outer():\n    @mutate()\n    def inner():\n        return 1\n    return inner\n\n\n"
         "def run():\n    return (outer(), outer())\n", True),
        (_A05_PREAMBLE + "def outer():\n    def inner(x=1):\n        return x\n    return inner\n\n\n"
         "def run():\n    return (outer(), outer())\n", False),
    ],
    ids=["positional-default", "keyword-default", "decorator", "constant-default"],
)
def test_r17_a05_nested_definition_time_expressions_join_the_outer_call_graph(source, expected):
    """A-05：巢狀 def 的 defaults、kw_defaults、decorators 在定義時執行，必須計入外層函式的呼叫圖。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


_A06_BOX = (
    "class Box:\n    @property\n    def value(self):\n        STATE.append(1)\n        return 1\n\n"
    "    def __add__(self, other):\n        STATE.append(2)\n        return self\n\n"
    "    def __bool__(self):\n        STATE.append(3)\n        return True\n\n\n"
)
_A06_PURE_BOX = (
    "class Box:\n    @property\n    def value(self):\n        return 1\n\n"
    "    def __add__(self, other):\n        return self\n\n"
    "    def __bool__(self):\n        return True\n\n\n"
)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        (_A06_BOX + "def run(box: Box):\n    return (box.value, box.value)\n", True),
        (_A06_BOX + "def run(box):\n    return (box.value, box.value)\n", True),
        (_A06_BOX + "def run(left: Box, right: Box):\n    return (left + right, left + right)\n", True),
        (_A06_BOX + "def run(box: Box):\n    return (not box, not box)\n", True),
        (_A06_PURE_BOX + "def run(box: Box):\n    return (box.value, box.value)\n", False),
        (_A06_PURE_BOX + "def run(left: Box, right: Box):\n    return (left + right, left + right)\n", False),
        (_A06_BOX + "def run():\n    total = 1\n    return (total + 1, total + 2)\n", False),
    ],
    ids=["stateful-property", "stateful-property-unknown-type", "stateful-add", "stateful-bool",
         "pure-property", "pure-add", "builtin-int-add"],
)
def test_r17_a06_properties_and_operator_protocols_are_analyzed(source, expected):
    """A-06：讀 property 與運算子、真值協定視同呼叫其本體，本體走同一套純度分析。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


def test_r17_a06_product_property_reads_resolve_to_analyzed_bodies():
    """A-06：產品 _EventJournal 的 property 與 import 進來的類別都納入候選，且產品讀取的每個 property 本體可證明為純。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    model = _PurityModel(ast.parse(source), source, module_loader=_purity_module_loader)
    properties, dunders = model.protocols()
    assert {"non_general", "registered_sources", "stop_run", "block_sides", "first_interrupt",
            "first_non_general"} <= set(properties)
    owners = {model_.label for model_, _function in (item for items in properties.values() for item in items)}
    assert len(owners) > 1, owners
    for name in ("non_general", "registered_sources", "stop_run", "block_sides", "first_interrupt"):
        for model_, function in properties[name]:
            if model_ is model:
                assert function in model.compute_pure(
                    _PURE_CALL_REASONS, _PURE_METHOD_RECEIVER_REASONS, _MUTATING_METHOD_NAMES, _EXTERNAL_CALL_ROOTS,
                ), (name, function.lineno)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("def mutate(x):\n    STATE.append(x)\n\n\ndef run(xs):\n    return [mutate(x) for x in xs]\n", True),
        ("def mutate(x):\n    STATE.append(x)\n\n\ndef run(xs):\n    return {mutate(x) for x in xs}\n", True),
        ("def mutate(x):\n    STATE.append(x)\n\n\ndef run(xs):\n    return [x for x in xs if mutate(x)]\n", True),
        ("def mutate(x):\n    STATE.append(x)\n\n\ndef run(xs, ys):\n    return [1 for x in xs for y in mutate(x)]\n",
         True),
        ("def mutate(x):\n    STATE.append(x)\n\n\ndef run(xs):\n    return [x for x in mutate(xs)]\n", False),
        ("def text(x):\n    return str(x)\n\n\ndef run(xs):\n    return [text(x) for x in xs]\n", False),
    ],
    ids=["element", "set-element", "condition", "second-level-iterable", "first-iterable-once", "pure-element"],
)
def test_r17_a07_impure_calls_inside_a_comprehension_count_as_repeatable(source, expected):
    """A-07：推導式的元素、條件與第二層以後的 iterable 若含不純呼叫，至少計兩次；第一層 iterable 計一次。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


_A08_STATE = "from dataclasses import dataclass\n\n\n"


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        (_A08_STATE + "@dataclass\nclass Box:\n    value: int = 0\n\n    def __post_init__(self):\n"
         "        STATE.append(1)\n\n\ndef run():\n    return (Box(), Box())\n", True),
        ("class Box:\n    def __init__(self):\n        STATE.append(1)\n\n\ndef run():\n    return (Box(), Box())\n",
         True),
        ("class Box:\n    def __new__(cls):\n        STATE.append(1)\n        return object.__new__(cls)\n\n\n"
         "def run():\n    return (Box(), Box())\n", True),
        (_A08_STATE + "@dataclass\nclass Base:\n    def __post_init__(self):\n        STATE.append(1)\n\n\n"
         "@dataclass\nclass Box(Base):\n    value: int = 0\n\n\ndef run():\n    return (Box(), Box())\n", True),
        ("def register(cls):\n    STATE.append(cls)\n    return cls\n\n\n@register\nclass Box:\n    value = 0\n\n\n"
         "def run():\n    return (Box(), Box())\n", True),
        ("class Meta(type):\n    def __call__(cls):\n        STATE.append(1)\n\n\nclass Box(metaclass=Meta):\n"
         "    value = 0\n\n\ndef run():\n    return (Box(), Box())\n", True),
        (_A08_STATE + "@dataclass\nclass Box:\n    value: int = 0\n\n\ndef run():\n    return (Box(), Box())\n", False),
        (_A08_STATE + "@dataclass(frozen=True)\nclass Box:\n    value: int = 0\n\n\ndef run():\n    return (Box(), Box())\n",
         False),
    ],
    ids=["post-init", "init", "new", "base-class-post-init", "class-decorator", "metaclass",
         "plain-dataclass", "frozen-dataclass"],
)
def test_r17_a08_class_construction_runs_are_analyzed(source, expected):
    """A-08：建構時會執行的程式（__init__、__new__、__post_init__、decorator、metaclass、基底類別）都要分析。"""
    violations = _purity_violations(source)
    assert bool(violations) is expected, violations


@pytest.mark.parametrize(
    ("source", "expected_names"),
    [
        ("def f():\n    try:\n        work()\n    except BaseException as exc:\n        record(exc)\n", {"BaseException"}),
        ("def f():\n    try:\n        work()\n    except:\n        record()\n", {"<bare>"}),
        ("def f():\n    try:\n        work()\n    except (OSError, KeyboardInterrupt) as exc:\n        record(exc)\n",
         {"(OSError, KeyboardInterrupt)"}),
        ("CATCH = BaseException\n\n\ndef f():\n    try:\n        work()\n    except CATCH as exc:\n        record(exc)\n",
         {"CATCH"}),
        ("def f():\n    try:\n        work()\n    except KeyboardInterrupt as exc:\n        record(exc)\n", {"KeyboardInterrupt"}),
        ("def f():\n    try:\n        work()\n    except SystemExit as exc:\n        record(exc)\n", {"SystemExit"}),
        ("GROUP = (ValueError, SystemExit)\n\n\ndef f():\n    try:\n        work()\n    except GROUP as exc:\n"
         "        record(exc)\n", {"GROUP"}),
        ("def f():\n    try:\n        work()\n    except Exception as exc:\n        record(exc)\n", set()),
        ("def f():\n    try:\n        work()\n    except (OSError, ValueError) as exc:\n        record(exc)\n", set()),
    ],
    ids=["literal-base-exception", "bare", "tuple", "alias", "keyboard-interrupt", "system-exit",
         "alias-to-tuple", "exception-control", "tuple-without-interrupts-control"],
)
def test_r17_a23_handlers_that_can_catch_k_or_s_are_resolved_by_type(source, expected_names):
    """A-23：以型別解析列出所有可能捕捉 K 或 S 的 handler：裸 except、tuple、別名與直接指名都要被列入。"""
    found = _baseexception_handlers(source)
    assert {item["caught"] for item in found} == expected_names, found


def test_r17_a23_product_interrupt_handlers_match_audit_table_and_use_the_literal_form():
    """A-23：產品中可捕捉 K／S 的 handler 與一般例外稽核表交叉核對；其他形式以 AST 守門禁止。

    採取的作法：掃描涵蓋由型別解析自動延伸（`_baseexception_handlers`），產品目前只有字面
    `except BaseException as <名稱>`；裸 except、tuple、別名與直接指名 K／S 都加 AST 守門禁止出現，
    日後若需要，必須先擴充涵蓋表並更新本守門。
    """
    handlers = _baseexception_handlers()
    assert handlers
    assert {item["caught"] for item in handlers} == {"BaseException"}, [
        (item["qualname"], item["caught"]) for item in handlers if item["caught"] != "BaseException"
    ]
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    aliases = _handler_aliases(ast.parse(source))
    inventory = [entry for entry in _exception_handler_inventory()
                 if entry[1] not in {"finally", "suppress"}
                 and _handler_catches_interrupts(
                     None if entry[1] == "<bare>" else ast.parse(entry[1], mode="eval").body, aliases)]
    assert len(inventory) == len(handlers), (inventory, [item["locator"] for item in handlers])
    table = {entry[:4] for entry in _EXCEPTION_HANDLER_AUDIT}
    assert {entry for entry in inventory} <= table
    assert {(item["qualname"], item["caught"], item["text"]) for item in handlers} == {
        entry[:3] for entry in inventory
    }


@pytest.mark.parametrize(
    ("source", "expected_count"),
    [
        ("from tools.stage3.ab_diff import diff_l15 as diff\n\n\ndef run(manifest):\n    return diff(manifest)\n", 1),
        ("from tools.stage3.proc import run_cmd\n\n\ndef run(runner=run_cmd):\n    return other(runner)\n", 2),
        ("from tools.stage3 import ab_diff\n\n\ndef run(fn=ab_diff.diff_l15):\n    return other(fn)\n", 2),
        ("from tools.stage3 import ab_diff\n\n\ndef run():\n    alias = ab_diff.diff_l15\n    return alias()\n", 1),
        ("from tools.stage3 import ab_diff\n\n\ndef run(manifest):\n    return ab_diff.diff_l15(manifest)\n", 0),
        ("from tools.stage3.reason_codes import HarnessError\n\n\ndef run(code):\n    raise HarnessError(code)\n", 0),
        ("from tools.stage3.suites import SuiteRun\n\n\ndef run(item: SuiteRun) -> SuiteRun:\n    return item\n", 0),
    ],
    ids=["from-import-alias-call", "default-callable-unregistered", "module-attribute-default",
         "assignment-alias", "registered-module-call-control", "registered-non-dependency-control",
         "annotation-only-control"],
)
def test_r17_a24_external_callables_must_be_registered_or_called_through_the_table(source, expected_count):
    """A-24：from-import 的函式、預設參數與賦值綁定的外部 callable，出現在未登錄位置就 FAIL。"""
    violations = _external_callable_violations(ast.parse(source), source)
    assert len(violations) == expected_count, violations


@pytest.mark.parametrize(
    ("source", "expected_count"),
    [
        ("from tools.stage3.proc import run_cmd\n\n\ndef run(runner=run_cmd):\n    return other(runner, 1)\n", 2),
        ("from tools.stage3.proc import run_cmd\n\n\ndef run_ab(run=run_cmd):\n    return other(run)\n", 1),
        ("from tools.stage3.proc import run_cmd\n\n\ndef run_ab(run=run_cmd):\n    return other(run=run)\n", 0),
        ("from tools.stage3.proc import run_cmd\n\n\ndef run_ab(run=run_cmd):\n    return run([1])\n", 1),
        ("from tools.stage3.proc import run_cmd\n\n\ndef run_ab(run=run_cmd):\n    "
         "return _call_dependency(state, 'p', helper, run)\n", 0),
    ],
    ids=["unregistered-default-and-positional", "positional-pass", "same-name-keyword-pass", "direct-call",
         "dependency-call-argument"],
)
def test_r17_a24_callback_parameters_are_passed_only_through_registered_positions(source, expected_count):
    """A-24：以位置參數傳遞 callback 等未登錄的路徑必須被擋下；同名關鍵字與依賴呼叫的引數位置合法。"""
    violations = _external_callable_violations(ast.parse(source), source)
    assert len(violations) == expected_count, violations


@pytest.mark.parametrize(("source", "expected_count"), [
    ("from tools.stage3 import dut_state\n\n\ndef f():\n    return getattr(dut_state.cleanup_instance, '__code__', None)\n", 0),
    ("from tools.stage3 import dut_state\n\n\ndef f():\n    return getattr(dut_state.cleanup_instance, '__call__', None)\n", 1),
    ("from tools.stage3 import dut_state\n\n\ndef f():\n    return max(dut_state.cleanup_instance, 1)\n", 1),
], ids=["code-object-read", "other-attribute", "other-function"])
def test_r20_a24_external_reference_only_registered_for_reading_the_code_object(source, expected_count):
    """第 20 輪：登錄的非呼叫位置只放行「getattr(外部名稱, "__code__")」，其他讀取或傳遞仍被擋下。"""
    assert len(_external_callable_violations(ast.parse(source), source)) == expected_count


def test_r17_a24_product_external_callables_are_all_registered():
    """A-24：產品中所有外部 callable 的位置都已登錄，且登錄的接點都存在於依賴上限表。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    violations = _external_callable_violations(ast.parse(source), source)
    assert not violations, violations
    for key, points in _EXTERNAL_DEFAULT_CALLABLES.items():
        assert set(points) <= set(_DEPENDENCY_CALL_LIMITS), (key, set(points) - set(_DEPENDENCY_CALL_LIMITS))
    assert all(reason.strip() for reason in _EXTERNAL_NON_DEPENDENCY_NAMES.values())


# ==== 第 17 輪稽核修正 C 批（A-20、A-21、A-22、A-25、A-26、A-27、A-30、A-31）=====================================
#
# 取樣分母、handler 涵蓋與反向樣本獨立。本節測試一律以 test_r17_aNN_ 開頭。


def _a20_fake_handler():
    return {"locator": ("h", "_record_interrupt(...)", 1), "qualname": "h", "try": (10, 20),
            "first": (21, 21), "body": (21, 25)}


def _a20_fake_record(_tmp_path, _monkeypatch, _scenario):
    """替身記錄：同一個 handler 行在兩個輪側 scope 各出現一次（第一入口 A、第二入口 B）。"""
    return SimpleNamespace(keys=[("h", 12, (1, "A", "p", 1)), ("h", 12, (1, "B", "p", 1))], proof_at_key={})


def _a20_fake_run(window, bad_side):
    def run(_cell, _monkeypatch, _scenario, _handler, key_k, *, key_s=None, record=None):
        scan = SimpleNamespace(phase="window", window_keys=list(window), injected_s=key_s is not None)
        found = ["2:重拋的不是注入物件"] if key_s is not None and key_k[2][1] == bad_side else []
        return scan, found

    return run


def test_r17_a20_every_reachable_entry_is_injected_in_full_mode(tmp_path, monkeypatch):
    """A-20：同一個 handler，第一入口正常、第二入口的 S 路徑違反 I2；全量模式必須抓到，固定子集只走代表入口。"""
    monkeypatch.setitem(globals(), "_HSCAN_ORDER", ("all-pass",))
    handler = _a20_fake_handler()
    run = _a20_fake_run([("h", 22, (1, "A", "q", 1))], "B")
    details = []
    (tmp_path / "full").mkdir()
    _coverage, violations, cells = _hscan(tmp_path / "full", monkeypatch, [handler], all_entries=True,
                                          details=details, run=run, record=_a20_fake_record)
    assert [item[1] for item in violations] == [("h", 22, (1, "A", "q", 1))], violations
    assert len(details[0]["entries"]) == 2 and cells == 2, details
    assert details[0]["candidates"] == 2
    assert _hscan_coverage_violations([handler], details, {}) == []
    (tmp_path / "fixed").mkdir()
    _coverage, fixed_violations, fixed_cells = _hscan(tmp_path / "fixed", monkeypatch, [handler],
                                                      run=run, record=_a20_fake_record)
    assert fixed_violations == [] and fixed_cells == 1
    # 入口分母以「情境、行」計時，同一行的不同 scope 只算一個入口（較低成本的全量設定）。
    (tmp_path / "lines").mkdir()
    line_details = []
    _hscan(tmp_path / "lines", monkeypatch, [handler], all_entries=True, by_line=True, details=line_details,
           run=run, record=_a20_fake_record)
    assert len(line_details[0]["entries"]) == 1


@_settrace_only
def test_r17_a30_window_key_carries_scope_and_each_scope_is_sampled(monkeypatch):
    """A-30：S 的視窗鍵帶 (round, side, point, attempt)；同一行在不同 scope 各自取樣，後一個 scope 也會被注入。"""
    code = _a30_window_function.__code__
    monkeypatch.setitem(globals(), "_AB_RUNNER_CODE_FILE", code.co_filename)
    handler = {"qualname": code.co_qualname, "first": (0, 0), "body": (0, 10 ** 9), "try": (0, 0)}

    def drive(scan):
        scan.phase = "window"
        previous = sys.gettrace()
        sys.settrace(scan._global)
        try:
            return contextvars.Context().run(_a30_window_function)
        finally:
            sys.settrace(previous)

    recorder = _DoubleScan(None, None, handler)
    drive(recorder)
    assignment = [key for key in recorder.window_keys if _line_text(key[1]) == "seen = side"]
    assert [key[2] for key in assignment] == [(1, "A", "side.probe", 1), (1, "B", "side.probe", 1)], assignment
    target = assignment[1]
    seen_scopes = []
    scan = _DoubleScan(None, None, handler, key_s=target, s_exc=SystemExit(30))
    scan.on_inject = lambda: seen_scopes.append(ab_runner._EVENT_CONTEXT.get())
    with pytest.raises(SystemExit):
        drive(scan)
    assert scan.injected_s and seen_scopes == [(1, "B", "side.probe", 1)], seen_scopes


def _a30_window_function():
    for side in ("A", "B"):
        with ab_runner._event_scope(1, side, "side.probe", 1):
            seen = side
    return seen


def test_r17_a31_empty_window_of_a_hit_handler_fails(tmp_path, monkeypatch):
    """A-31：已命中的 handler 若 S 視窗為空（或注入數不等於分母），全量涵蓋必須 FAIL。"""
    monkeypatch.setitem(globals(), "_HSCAN_ORDER", ("all-pass",))
    handler = _a20_fake_handler()
    for window, injected_ok, expected in (
        ([], True, "視窗為空"),
        ([("h", 22, None)], False, "不等於分母"),
        ([("h", 22, None)], True, None),
    ):
        base = _a20_fake_run(window, "none")

        def run(*args, _base=base, _injected_ok=injected_ok, **kwargs):
            scan, found = _base(*args, **kwargs)
            scan.injected_s = scan.injected_s and _injected_ok
            return scan, found

        details = []
        case = tmp_path / f"case{len(window)}{injected_ok}"
        case.mkdir()
        _hscan(case, monkeypatch, [handler], all_entries=True, details=details, run=run,
               record=_a20_fake_record)
        problems = _hscan_coverage_violations([handler], details, {})
        if expected is None:
            assert problems == [], problems
        else:
            assert problems and all(item.startswith("A31:") for item in problems), problems
            assert any(expected in item for item in problems), problems
    # 沒有任何入口、又沒有登錄為不可達：證據不足。
    assert _hscan_coverage_violations([handler], [{"locator": handler["locator"], "candidates": 0,
                                                    "entries": []}], {})
    assert _hscan_coverage_violations([handler], [], {handler["locator"]: "原因"}) == []


def test_r17_a31_unreachable_registry_is_checked_against_the_product_ast():
    """A-31：不可達登錄表要有 AST 核對：locator 必須是產品中真實存在的 handler，且附理由。"""
    handlers = _baseexception_handlers()
    assert _hscan_unreachable_problems(_HSCAN_UNREACHABLE, handlers) == []
    known = handlers[0]["locator"]
    assert _hscan_unreachable_problems({known: "說明"}, handlers) == []
    assert _hscan_unreachable_problems({("nope", "x", 1): "說明"}, handlers)
    assert _hscan_unreachable_problems({known: "  "}, handlers)


# ---- A-21：只有 S 先到才會走的路徑（作法 2：AST 證明） ---------------------------------------------------
#
# 作法選擇：AST 證明。產品依 K／S 分支的地方，本體只做純值選擇：條件運算式的兩臂、或對區域名稱（及區域建立的
# 容器）賦值，且呼叫只限登錄的純函式。所以 S 先到時多走的敘述只改區域值，中斷落在其中等同落在分支之後
# 第一個共同敘述之前，已由 K 的逐行掃描與單注入 S 取樣涵蓋。證明不成立的分支必須改用作法 1（雙注入以 S
# 為第一個中斷記錄視窗）補掃；目前產品沒有這樣的分支。

_KS_TYPE_NAMES = frozenset({"KeyboardInterrupt", "SystemExit"})
# 分支內允許呼叫的函式；非 builtin 者另以 AST 證明其本體只動區域名稱。
_KS_PURE_CALLS = {"isinstance": "builtin 型別判斷", "_system_exit_code": "只讀 exc.code 並回傳 tuple（AST 另證明）"}


def _ks_mentions_type(node):
    return any(isinstance(item, ast.Name) and item.id in _KS_TYPE_NAMES for item in ast.walk(node))


def _ks_is_exception_negation(node):
    """`not isinstance(x, Exception)`：S（非一般例外）分支的判斷。"""
    return (isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not) and isinstance(node.operand, ast.Call)
            and isinstance(node.operand.func, ast.Name) and node.operand.func.id == "isinstance"
            and len(node.operand.args) == 2 and isinstance(node.operand.args[1], ast.Name)
            and node.operand.args[1].id == "Exception")


def _ks_pure_expression(node, pure_calls):
    if isinstance(node, (ast.Constant, ast.Name)):
        return True
    if isinstance(node, ast.Attribute):
        # 登錄為值函式的唯讀 property（first_interrupt 等）：讀取只得到純值；底座必須是名稱或屬性鏈。
        base = node.value
        while isinstance(base, ast.Attribute):
            base = base.value
        return node.attr in _KS_VALUE_PROPERTIES and isinstance(base, ast.Name)
    if isinstance(node, (ast.Tuple, ast.List)):
        return all(_ks_pure_expression(item, pure_calls) for item in node.elts)
    if isinstance(node, ast.IfExp):
        return all(_ks_pure_expression(item, pure_calls) for item in (node.test, node.body, node.orelse))
    if isinstance(node, ast.BoolOp):
        return all(_ks_pure_expression(item, pure_calls) for item in node.values)
    if isinstance(node, ast.UnaryOp):
        return _ks_pure_expression(node.operand, pure_calls)
    if isinstance(node, ast.Compare):
        return all(_ks_pure_expression(item, pure_calls) for item in [node.left, *node.comparators])
    if isinstance(node, ast.Call):
        return (isinstance(node.func, ast.Name) and node.func.id in pure_calls and not node.keywords
                and all(_ks_pure_expression(item, pure_calls) for item in node.args))
    return False


def _ks_pure_statement(statement, containers, pure_calls):
    if isinstance(statement, ast.Pass):
        return True
    if isinstance(statement, (ast.Assign, ast.AnnAssign)):
        targets = statement.targets if isinstance(statement, ast.Assign) else [statement.target]
        if statement.value is None or not _ks_pure_expression(statement.value, pure_calls):
            return False

        def local_target(target):
            if isinstance(target, ast.Name):
                return True
            if isinstance(target, ast.Tuple):
                return all(local_target(item) for item in target.elts)
            return (isinstance(target, ast.Subscript) and isinstance(target.value, ast.Name)
                    and target.value.id in containers and _ks_pure_expression(target.slice, pure_calls))

        return all(local_target(target) for target in targets)
    if isinstance(statement, ast.If):
        return (_ks_pure_expression(statement.test, pure_calls)
                and all(_ks_pure_statement(item, containers, pure_calls) for item in statement.body)
                and all(_ks_pure_statement(item, containers, pure_calls) for item in statement.orelse))
    return False


def _ks_pure_function(function, pure_calls):
    """被分支呼叫的函式本體只動區域名稱：沒有屬性／下標寫入、global／nonlocal，呼叫只限 isinstance。"""
    for node in ast.walk(function):
        if isinstance(node, (ast.Global, ast.Nonlocal, ast.Await, ast.Yield, ast.YieldFrom, ast.Delete)):
            return False
        if isinstance(node, (ast.Assign, ast.AugAssign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            stack = list(targets)
            while stack:
                target = stack.pop()
                if isinstance(target, ast.Tuple):
                    stack.extend(target.elts)
                elif not isinstance(target, ast.Name):
                    return False
        if isinstance(node, ast.Call) and not (isinstance(node.func, ast.Name) and node.func.id == "isinstance"):
            return False
    return True


# R18-01：K／S 分支的辨識改以資料流為準（作法 1），不只看判斷式有沒有提到 KeyboardInterrupt／SystemExit。
# 例外來源：`except ... as NAME`（捕捉型別不全是一般例外者）、註記為 BaseException 的參數與變數，以及由它們
# 經賦值、屬性、下標導出的區域名稱；R19-02（編排者裁定）再補三類來源：（a）入冊 sink 回傳的事件列、（b）journal 的
# 原始中斷屬性、（c）事件列的 `exception_type` 讀取。
# 凡分支（if、elif、while、條件運算式、match、and／or 短路、推導式的 if）的判斷式讀到例外來源，除下列
# 讀法外，一律視為 K／S 分支，本體必須通過「純值選擇」證明：
#   - `isinstance(x, Exception)`／`isinstance(x, BaseException)`／只含一般例外型別的 isinstance（不分 K、S）；
#   - 與 None 的 is／is not 比較、兩個物件之間的 is／is not identity 比較（不帶型別資訊），及來源名稱本身的真值
#     （物件、清單是否為空不揭露型別）；
#   - 事件列的 `["seq"]`、`["attempt"]`、`.get("seq")`（序號與嘗試次數不帶型別資訊；形狀限定為常數字串下標）；
#   - 傳給登錄的 sink 的引數。
# 與資料流並行、不看來源的「判別式規則」（R19-02）：判斷式的任何運算元使用 K／S 判別式（`hasattr(x, "code")`、
# `getattr(x, "code", …)`、`type(x)`、`_system_exit_code(…)`，以及型別名稱 KeyboardInterrupt／SystemExit）就是 K／S 分支。
#
# ledger（R19-02，編排者裁定，未做為來源者與理由）：
#   - 一般函式回傳值追蹤（逐位置追蹤 tuple）：實測會把依賴結果的整段收尾與判定邏輯標成 K／S 分支（133 個命中），
#     不做；依賴包裝回傳的例外物件（審查者 X4）改由判別式規則與差分選集抓到。
#   - 事件列的 `verdict`、`reason_code` 讀取：它們是 reducer 與收尾判定的正常輸入，列入會把整個判定邏輯標成 K／S
#     分支（31 個命中，含上列）；X1 這類改由 sink 回傳值來源抓到。
_KS_SINKS = {
    "_record_interrupt": "只把原物件追加到 journal 的原始中斷清單（結構規則一），回傳 None；呼叫本身是 sink",
    "_emit_exception": "依型別與接點規則組事件後入冊；呼叫本身是 sink，回傳的事件列是來源（verdict、exception_type 由例外型別決定）",
    "_emit_candidate": "入冊候選事件並登記 abort；呼叫本身是 sink，回傳的事件列是來源",
    "_emit_observation": "入冊 observation 事件；呼叫本身是 sink，回傳的事件列是來源",
}
# 回傳事件列的 sink（回傳值是來源；`_record_interrupt` 回傳 None）。
_KS_SINK_RETURNS = ("_emit_exception", "_emit_candidate", "_emit_observation")
# 事件列下標與 `.get` 讀取不帶型別資訊者（形狀限定：常數字串下標）。
_KS_PLAIN_ROW_KEYS = {"seq": "事件序號", "attempt": "嘗試次數"}
# 事件列帶型別資訊的欄位（只列 exception_type；verdict、reason_code 見上方 ledger）。
_KS_TYPED_ROW_KEYS = {"exception_type": "例外型別名稱"}
# journal 的原始中斷屬性（含原物件）；以 AST 核對 `_EventJournal` 真的有這些屬性。
_KS_JOURNAL_ATTRS = {
    "interrupts": "原始中斷清單（含原物件）",
    "first_interrupt": "最早的原始中斷物件",
    "non_general": "非一般例外事件的 (seq, 原物件) 清單",
    "first_non_general": "最早的非一般例外原物件",
}
# 唯讀 property，登錄為值函式（見 _KS_VALUE_FUNCTIONS）；讀它的結果是純值，可出現在短路的後續運算。
_KS_VALUE_PROPERTIES = ("first_interrupt", "first_non_general")
# 判別式規則：以 K／S 的區別為用途的呼叫。
_KS_DISCRIMINATOR_CALLS = ("type", "_system_exit_code")
_KS_DISCRIMINATOR_ATTRIBUTE_NAMES = ("code",)


# 只回傳值的診斷函式：本體可以依例外內容分支，但沒有任何狀態寫入，呼叫只限 builtin、彼此與唯讀的原因碼登錄表，
# 所以分支只是在選回傳值（不會讓 S 走獨有的狀態變更路徑）。AST 核對見 test_r18_01_value_function_registry_*。
_KS_VALUE_FUNCTIONS = {
    "_safe_type_name": "回傳型別名稱字串",
    "_harness_code": "回傳 HarnessError 的受控原因碼或 None",
    "_exception_label": "回傳型別名稱與受控碼的標籤",
    "_diagnostic_message": "回傳最後 RuntimeError 的診斷文字",
    "_system_exit_code": "回傳 (是否整數碼, 碼) tuple",
    "first_interrupt": "唯讀 property：回傳最早的原始中斷物件或 None（AST 核對沒有狀態寫入）",
    "first_non_general": "唯讀 property：回傳最早的非一般例外原物件或 None（AST 核對沒有狀態寫入）",
}
_KS_VALUE_CALLS = frozenset({"reason_codes._load_registry"})
# 只含 builtin 一般例外型別以外、已核對為 Exception 子類的產品型別。
_KS_ORDINARY_TYPES = {"HarnessError": "reason_codes.HarnessError 是 Exception 子類（test_r18_01 核對）"}


def _ks_value_function_problems(function, value_functions):
    """函式沒有狀態寫入、global／nonlocal、await／yield，且呼叫只限 builtin、登錄的值函式與唯讀登錄表。"""
    problems = []
    for node in ast.walk(function):
        if isinstance(node, (ast.Global, ast.Nonlocal, ast.Await, ast.Yield, ast.YieldFrom, ast.Delete)):
            problems.append((node.lineno, type(node).__name__))
        elif isinstance(node, (ast.Attribute, ast.Subscript)) and isinstance(node.ctx, (ast.Store, ast.Del)):
            problems.append((node.lineno, "state store"))
        elif isinstance(node, ast.Call):
            name = _dotted(node.func)
            if not (name in value_functions or name in _KS_VALUE_CALLS or
                    (isinstance(node.func, ast.Name) and hasattr(builtins, node.func.id))
                    or (isinstance(node.func, ast.Attribute) and node.func.attr == "get")):
                problems.append((node.lineno, f"call {name}"))
    return problems


def _ks_annotation_mentions_base(annotation):
    return annotation is not None and "BaseException" in ast.unparse(annotation)


def _ks_ordinary_exception_type(node):
    """型別運算式只含 builtin 一般例外型別（Exception 的子類，但不是 BaseException 本身）。"""
    names = [item for item in (node.elts if isinstance(node, ast.Tuple) else [node])]
    if not names:
        return False
    for item in names:
        if not isinstance(item, ast.Name):
            return False
        found = getattr(builtins, item.id, None)
        if item.id in _KS_ORDINARY_TYPES:
            continue
        if not (isinstance(found, type) and issubclass(found, Exception)):
            return False
    return True


def _ks_branch_problems(source, *, dataflow=True, debug=None, sink_returns=True, journal=True,
                        discriminators=True, identity_exempt=True):
    """回傳依 K／S 分支但本體不是純值選擇的位置：[(函式, 行號, 原因)]；另回傳找到的分支數。"""
    tree = ast.parse(source)
    parents = {child: parent for parent in ast.walk(tree) for child in ast.iter_child_nodes(parent)}
    all_functions = [node for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))]
    functions = {node.name: node for node in all_functions}
    pure_calls = {name for name in _KS_PURE_CALLS
                  if name == "isinstance" or (name in functions and _ks_pure_function(functions[name], pure_calls={"isinstance"}))}
    problems, sites = [], 0

    def function_of(node):
        while node is not None and not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            node = parents.get(node)
        return node

    def owner(node):
        names = []
        while node is not None:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                names.append(node.name)
            node = parents.get(node)
        return ".".join(reversed(names)) or "<module>"

    def containers_of(node):
        node = function_of(node)
        names = set()
        for item in ast.walk(node) if node is not None else ():
            if isinstance(item, (ast.Assign, ast.AnnAssign)) and isinstance(item.value, (ast.Dict, ast.List, ast.Set)):
                for target in (item.targets if isinstance(item, ast.Assign) else [item.target]):
                    if isinstance(target, ast.Name):
                        names.add(target.id)
        return names

    def own_nodes(function):
        stack = list(function.body)
        while stack:
            node = stack.pop()
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            yield node
            stack.extend(ast.iter_child_nodes(node))

    # ---- 資料流：每個函式的來源名稱（sources）與導出名稱（derived）----
    sources = {function: set() for function in all_functions}
    derived = {function: set() for function in all_functions}

    local_names = {}

    def locals_of(function):
        """函式自己綁定的名稱（參數、賦值、for／with／except 目標）；內層同名時遮蔽外層的污染。"""
        if function not in local_names:
            names = {arg.arg for arg in [*function.args.posonlyargs, *function.args.args, *function.args.kwonlyargs]}
            for node in own_nodes(function):
                if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
                    names.add(node.id)
                elif isinstance(node, ast.ExceptHandler) and node.name:
                    names.add(node.name)
            local_names[function] = names
        return local_names[function]

    def collect(function, tables):
        names, shadow = set(), set()
        while function is not None:
            for table in tables:
                names |= table[function] - shadow
            shadow |= locals_of(function)
            function = function_of(parents.get(function))
        return names

    def taint_of(function):
        return collect(function, (sources, derived))

    def source_names_of(function):
        return collect(function, (sources,))

    def uses(node, tainted):
        """判斷式內帶資訊地讀到例外來源的位置（Name 或回傳來源的 Call）。"""
        if isinstance(node, ast.Call):
            func = node.func
            if isinstance(func, ast.Name) and func.id in _KS_SINKS:
                if sink_returns and func.id in _KS_SINK_RETURNS:
                    yield node  # sink 回傳的事件列是來源；引數內的讀取不另算
                return
            if (isinstance(func, ast.Attribute) and func.attr == "get" and node.args
                    and isinstance(node.args[0], ast.Constant)):
                if node.args[0].value in _KS_PLAIN_ROW_KEYS:
                    return  # `.get("seq")`：不帶型別資訊
                if journal and node.args[0].value in _KS_TYPED_ROW_KEYS:
                    yield node
                    return
            if (isinstance(func, ast.Name) and func.id == "isinstance" and len(node.args) == 2
                    and (_ks_ordinary_exception_type(node.args[1])
                         or (isinstance(node.args[1], ast.Name) and node.args[1].id in {"Exception", "BaseException"}))):
                return
        elif isinstance(node, ast.Compare):
            operands = [node.left, *node.comparators]
            if (identity_exempt and all(isinstance(op, (ast.Is, ast.IsNot)) for op in node.ops)
                    and all(isinstance(item, (ast.Name, ast.Attribute, ast.Constant)) for item in operands)):
                return  # 兩個物件之間的 identity 比較不帶型別資訊（形狀限定：只有名稱、屬性、常數）
            if (all(isinstance(op, (ast.Is, ast.IsNot)) for op in node.ops)
                    and any(isinstance(item, ast.Constant) and item.value is None for item in operands)
                    and all(isinstance(item, (ast.Name, ast.Constant)) for item in operands)):
                return  # 只問「有沒有那個物件」，不讀它的內容
        elif isinstance(node, (ast.GeneratorExp, ast.ListComp, ast.SetComp)):
            element = node.elt
            if (identity_exempt and isinstance(element, ast.Compare)
                    and all(isinstance(op, (ast.Is, ast.IsNot)) for op in element.ops)
                    and all(isinstance(item, (ast.Name, ast.Attribute, ast.Constant))
                            for item in [element.left, *element.comparators])
                    and all(not generator.ifs for generator in node.generators)):
                return  # 「清單裡有沒有這個物件」：元素只是 identity 比較，結果不帶型別資訊（形狀限定）
            for child in ast.iter_child_nodes(node):
                yield from uses(child, tainted)
            return
        elif isinstance(node, ast.Subscript) and isinstance(node.slice, ast.Constant):
            if node.slice.value in _KS_PLAIN_ROW_KEYS:
                return  # `["seq"]`、`["attempt"]`：不帶型別資訊的下標讀取
            if journal and node.slice.value in _KS_TYPED_ROW_KEYS:
                yield node
                return
        elif isinstance(node, ast.Attribute):
            if journal and node.attr in _KS_JOURNAL_ATTRS and isinstance(node.ctx, ast.Load):
                yield node
                return
        elif isinstance(node, ast.Name):
            if isinstance(node.ctx, ast.Load) and node.id in tainted:
                yield node
            return
        for child in ast.iter_child_nodes(node):
            yield from uses(child, tainted)

    def discriminates(test):
        """判別式規則：判斷式的任何運算元使用 K／S 判別式（不看來源）。"""
        if not discriminators:
            return False
        for node in ast.walk(test):
            if not isinstance(node, ast.Call):
                continue
            func = node.func
            if isinstance(func, ast.Name):
                if func.id in _KS_DISCRIMINATOR_CALLS:
                    return True
                if (func.id in {"hasattr", "getattr"} and len(node.args) >= 2
                        and isinstance(node.args[1], ast.Constant)
                        and node.args[1].value in _KS_DISCRIMINATOR_ATTRIBUTE_NAMES):
                    return True
        return False

    def test_uses(test, function):
        """判斷式的資訊讀取：來源名稱本身的真值不算（物件恆為真、清單空否不揭露型別），導出名稱的真值算。"""
        tainted, source_only = taint_of(function), source_names_of(function)
        found = []

        def visit(node):
            if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
                visit(node.operand)
            elif isinstance(node, ast.BoolOp):
                for item in node.values:
                    visit(item)
            elif isinstance(node, ast.Name) and node.id in source_only and node.id not in derived_of(function):
                return
            else:
                found.extend(uses(node, tainted))

        def derived_of(fn):
            return collect(fn, (derived,))

        visit(test)
        return found

    def target_names(target, positions=None):
        if isinstance(target, ast.Name):
            return [target.id]
        if isinstance(target, ast.Starred):
            return target_names(target.value)
        if isinstance(target, (ast.Tuple, ast.List)):
            names = []
            for index, item in enumerate(target.elts):
                if positions is None or "*" in positions or index in positions:
                    names.extend(target_names(item))
            return names
        return []

    if dataflow:
        for function in all_functions:
            args = [*function.args.posonlyargs, *function.args.args, *function.args.kwonlyargs]
            sources[function].update(arg.arg for arg in args if _ks_annotation_mentions_base(arg.annotation))
            for node in own_nodes(function):
                if isinstance(node, ast.ExceptHandler) and node.name is not None:
                    if node.type is None or not _ks_ordinary_exception_type(node.type):
                        sources[function].add(node.name)
                elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                    if _ks_annotation_mentions_base(node.annotation):
                        sources[function].add(node.target.id)
        changed = True
        while changed:
            changed = False
            for function in all_functions:
                tainted = taint_of(function)
                for node in own_nodes(function):
                    additions = []
                    if isinstance(node, ast.Assign):
                        if any(True for _ in uses(node.value, tainted)):
                            for target in node.targets:
                                additions += target_names(target)
                    elif isinstance(node, (ast.AugAssign, ast.AnnAssign)) and getattr(node, "value", None) is not None:
                        if any(True for _ in uses(node.value, tainted)):
                            additions += target_names(node.target)
                    elif isinstance(node, ast.NamedExpr):
                        if any(True for _ in uses(node.value, tainted)):
                            additions += target_names(node.target)
                    elif isinstance(node, (ast.For, ast.comprehension)):
                        if any(True for _ in uses(node.iter, tainted)):
                            additions += target_names(node.target)
                    elif isinstance(node, ast.With):
                        for item in node.items:
                            if item.optional_vars is not None and any(True for _ in uses(item.context_expr, tainted)):
                                additions += target_names(item.optional_vars)
                    for name in additions:
                        if name not in derived[function] and name not in sources[function]:
                            derived[function].add(name)
                            changed = True

    def pure_body(statements, containers, reason, node):
        for statement in statements:
            if not _ks_pure_statement(statement, containers, pure_calls):
                problems.append((owner(node), statement.lineno, reason))

    handled = set()

    def prove_chain(node, containers, label):
        """node 是 K／S 分支的 If／While；證明本體與（非 G 專屬的）else 分支。"""
        pure_body(node.body, containers, f"{label}本體含非純值選擇的敘述", node)
        orelse = node.orelse
        if isinstance(node, ast.If) and len(orelse) == 1 and isinstance(orelse[0], ast.If):
            elif_node = orelse[0]
            handled.add(elif_node)
            if _ks_is_exception_negation(elif_node.test):
                pure_body(elif_node.body, containers, "elif 分支本體含非純值選擇的敘述", node)
                return  # 最後的 else 只有 G 會走
            prove_chain(elif_node, containers, "elif 分支")
            return
        pure_body(orelse, containers, "else 分支含非純值選擇的敘述", node)

    def ks_flow(test, function):
        return (dataflow and bool(test_uses(test, function))) or discriminates(test)

    def ks_site(test, function):
        return (_ks_mentions_type(test) or discriminates(test)
                or (dataflow and bool(test_uses(test, function))))

    value_functions = {name for name in _KS_VALUE_FUNCTIONS
                       if name in functions and not _ks_value_function_problems(functions[name], _KS_VALUE_FUNCTIONS)}
    for node in ast.walk(tree):
        function = function_of(node)
        if function is not None and function.name in value_functions:
            continue
        if isinstance(node, (ast.If, ast.While)) and node not in handled and ks_site(node.test, function):
            sites += 1
            if not _ks_pure_expression(node.test, pure_calls) and _ks_mentions_type(node.test):
                problems.append((owner(node), node.lineno, "判斷式不是純運算式"))
            prove_chain(node, containers_of(node), "S／K 分支")
        elif isinstance(node, ast.IfExp) and ks_site(node.test, function):
            sites += 1
            for arm in (node.body, node.orelse):
                if not _ks_pure_expression(arm, pure_calls):
                    problems.append((owner(node), node.lineno, "條件運算式的臂含不純運算"))
        elif isinstance(node, ast.BoolOp) and (dataflow or discriminators):
            for index, item in enumerate(node.values[:-1]):
                if ks_flow(item, function):
                    sites += 1
                    for later in node.values[index + 1:]:
                        if not _ks_pure_expression(later, pure_calls):
                            problems.append((owner(node), node.lineno, "短路運算的後續運算含不純運算"))
                    break
        elif isinstance(node, ast.comprehension) and (dataflow or discriminators):
            if any(ks_flow(condition, function) for condition in node.ifs):
                sites += 1
                comprehension = parents.get(node)
                parts = [comprehension.elt] if hasattr(comprehension, "elt") else [comprehension.key, comprehension.value]
                for part in parts:
                    if not _ks_pure_expression(part, pure_calls):
                        problems.append((owner(node), part.lineno, "推導式的元素含不純運算"))
        elif isinstance(node, ast.Match) and (dataflow or discriminators) and ks_flow(node.subject, function):
            sites += 1
            for case in node.cases:
                pure_body(case.body, containers_of(node), "match 分支本體含非純值選擇的敘述", node)
        elif isinstance(node, ast.ExceptHandler) and node.type is not None and _ks_mentions_type(node.type):
            sites += 1
            pure_body(node.body, containers_of(node), "except K／S 分支本體含非純值選擇的敘述", node)
        elif (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "isinstance"
              and _ks_mentions_type(node)):
            # 值用途必須是賦值給區域名稱；If／IfExp 的判斷式已由上面的分支處理。
            parent = parents.get(node)
            in_test = False
            child = node
            while parent is not None and not isinstance(parent, ast.stmt):
                if isinstance(parent, ast.IfExp) and parent.test is child:
                    in_test = True
                child, parent = parent, parents.get(parent)
            if isinstance(parent, (ast.If, ast.While)) and parent.test is child:
                in_test = True
            if in_test:
                continue
            sites += 1
            if not (isinstance(parent, ast.Assign) and all(isinstance(target, ast.Name) for target in parent.targets)
                    and _ks_pure_expression(parent.value, pure_calls)):
                problems.append((owner(node), node.lineno, "K／S 判斷用在無法證明的位置"))
    if debug is not None:
        debug.update({f.name: (sorted(sources[f]), sorted(derived[f])) for f in all_functions})
    return problems, sites


def test_r17_a21_product_ks_branches_only_select_values():
    """A-21（作法 2）：產品中每個依 K／S 分支的本體只做純值選擇，所以 S 專屬路徑已由 K 視窗與 1/5 取樣涵蓋。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    problems, sites = _ks_branch_problems(source)
    assert sites >= 6, sites
    assert problems == [], problems


@pytest.mark.parametrize(
    ("source", "expect_problem"),
    [
        ("def emit(state, exc):\n    if isinstance(exc, KeyboardInterrupt):\n        verdict = 'A'\n"
         "    elif not isinstance(exc, Exception):\n        verdict = 'B'\n        state.journal.interrupts.clear()\n"
         "    else:\n        verdict = 'C'\n        note(exc)\n", True),
        ("def emit(state, exc):\n    if isinstance(exc, SystemExit):\n        state.lost = True\n", True),
        ("def emit(state, exc):\n    if isinstance(exc, SystemExit):\n        forget(state)\n", True),
        ("def emit(state, exc):\n    reason = (state.items.append(1) or 'a') if isinstance(exc, KeyboardInterrupt) else 'b'\n",
         True),
        ("def emit(state, exc):\n    if isinstance(exc, KeyboardInterrupt):\n        verdict = 'A'\n"
         "    elif not isinstance(exc, Exception):\n        verdict = 'B'\n    else:\n        verdict = 'C'\n"
         "        note(exc)\n", False),
        ("def _system_exit_code(exc):\n    try:\n        code = exc.code\n    except Exception:\n        return False, None\n"
         "    return True, code\n\n\ndef emit(exc):\n    row = {}\n    if isinstance(exc, SystemExit):\n"
         "        has_code, code = _system_exit_code(exc)\n        if has_code:\n            row['exit_code'] = code\n", False),
        ("def emit(exc):\n    reason = 'A' if isinstance(exc, KeyboardInterrupt) else 'B'\n", False),
    ],
    ids=["s-branch-clears-interrupts", "s-branch-attribute-store", "s-branch-unregistered-call",
         "ternary-arm-impure", "g-else-is-exempt", "local-only-exit-code-branch", "ternary-pure"],
)
def test_r17_a21_guard_rejects_s_only_branch_that_loses_the_first_interrupt(source, expect_problem):
    """A-21 反向樣本：S 專屬分支內加入會遺失第一個中斷的敘述，守門必須抓到；純值與 G 專屬分支則不報。"""
    problems, sites = _ks_branch_problems(source)
    assert sites >= 1
    assert bool(problems) is expect_problem, problems


@pytest.mark.parametrize(
    ("source", "expect_problem"),
    [
        ("def emit(state, exc: BaseException):\n    if hasattr(exc, 'code'):\n"
         "        state.journal.interrupts.clear()\n", True),
        ("def emit(state, exc: BaseException):\n    if type(exc).__name__ != 'SystemExit':\n"
         "        state.lost = True\n", True),
        ("def _system_exit_code(exc):\n    return True, getattr(exc, 'code', None)\n\n\n"
         "def emit(state, exc: BaseException):\n    if _system_exit_code(exc)[0]:\n        forget(state)\n", True),
        ("def emit(state, exc: BaseException):\n    is_exit = hasattr(exc, 'code')\n    if is_exit:\n"
         "        state.lost = True\n", True),
        ("def emit(state):\n    try:\n        run()\n    except BaseException as exc:\n"
         "        flag = getattr(exc, 'code', None) is not None\n        if flag:\n            forget(state)\n", True),
        ("def emit(state, exc: BaseException):\n    reason = 'a' if hasattr(exc, 'code') else state.other()\n", True),
        ("def emit(state, exc: BaseException):\n    hasattr(exc, 'code') and state.items.append(1)\n", True),
        ("def emit(state, exc: BaseException):\n    match type(exc).__name__:\n        case 'SystemExit':\n"
         "            state.lost = True\n", True),
        ("def emit(state, exc: BaseException):\n    while hasattr(exc, 'code'):\n        state.lost = True\n", True),
        # 對照：純值選擇、例外型別的 isinstance、與 None 比較、sink 引數都不算 K／S 分支。
        ("def emit(exc: BaseException):\n    reason = 'a' if hasattr(exc, 'code') else 'b'\n", False),
        ("def emit(state, exc: BaseException):\n    if isinstance(exc, Exception):\n        state.note = 1\n", False),
        ("def emit(state, exc: BaseException):\n    if exc is not None:\n        state.note = 1\n", False),
        ("def emit(state, exc: BaseException):\n    if _record_interrupt(state, exc):\n        state.note = 1\n", False),
    ],
    ids=["hasattr-branch", "type-name-branch", "exit-code-subscript-branch", "local-flag-branch", "handler-local-flag",
         "ternary-hasattr-impure-arm", "short-circuit", "match-type-name", "while-hasattr",
         "hasattr-pure-value", "isinstance-exception", "is-none", "sink-argument"],
)
def test_r18_01_guard_identifies_ks_branches_by_data_flow(source, expect_problem):
    """R18-01：不提 KeyboardInterrupt／SystemExit 名稱的 S 專屬分支也要被辨識為 K／S 分支（資料流），
    本體含不純敘述就違反；每個對照樣本只違反資料流辨識，不違反其他規則。"""
    problems, sites = _ks_branch_problems(source)
    assert bool(problems) is expect_problem, (problems, sites)
    if expect_problem:
        assert sites >= 1
        # 單點停用資料流辨識時（只剩型別名稱），同一份樣本不再被抓到。
        assert _ks_branch_problems(source, dataflow=False, discriminators=False)[0] == []


# R19-02（編排者裁定）：三類補充來源、判別式規則、identity 例外的反向樣本與正例。每個樣本在對應規則停用時回空。
_KS_R19_CASES = [
    # (id, 原始碼, 預期有問題, 停用的規則)
    ("x1-sink-return-verdict",
     "def emit(state, exc):\n    event = _emit_exception(state, 'p', exc)\n    if event['verdict'] == 'ABORTED':\n"
     "        state.lost = True\n", True, "sink_returns"),
    ("sink-return-seq-is-exempt",
     "def emit(state, exc):\n    event = _emit_exception(state, 'p', exc)\n    if event['seq'] > 1:\n"
     "        state.lost = True\n", False, None),
    ("sink-return-attempt-get-is-exempt",
     "def emit(state, exc):\n    event = _emit_candidate(state, 'p', 'v', None)\n    if event.get('seq'):\n"
     "        state.lost = True\n", False, None),
    ("x2-journal-interrupts-attribute",
     "def emit(state):\n    if state.journal.interrupts:\n        state.lost = True\n", True, "journal"),
    ("journal-first-non-general-attribute",
     "def emit(state):\n    if state.journal.first_non_general is not None and state.journal.non_general:\n"
     "        state.lost = True\n", True, "journal"),
    ("journal-exception-type-read",
     "def emit(state, row):\n    if row['exception_type'] == 'SystemExit':\n        state.lost = True\n", True, "journal"),
    ("journal-exception-type-get",
     "def emit(state, row):\n    if row.get('exception_type') == 'SystemExit':\n        state.lost = True\n", True, "journal"),
    ("verdict-read-is-not-a-source",
     "def emit(state, row):\n    if row['verdict'] == 'ABORTED':\n        state.lost = True\n", False, None),
    ("x2-journal-attribute-with-discriminator",
     "def emit(state):\n    if hasattr(state.journal.first_interrupt, 'code'):\n        state.lost = True\n",
     True, ("journal", "discriminators")),
    ("x4-dependency-return-with-discriminator",
     "def emit(state):\n    ok, value, _ = call_dependency(state)\n    if hasattr(value, 'code'):\n"
     "        state.lost = True\n", True, "discriminators"),
    ("discriminator-getattr-code",
     "def emit(state, value):\n    if getattr(value, 'code', None) == 7:\n        state.lost = True\n", True,
     "discriminators"),
    ("discriminator-type-name",
     "def emit(state, value):\n    if type(value).__name__ == 'SystemExit':\n        state.lost = True\n", True,
     "discriminators"),
    ("discriminator-type-comparison",
     "def emit(state, value, other):\n    if type(value) is type(other):\n        state.lost = True\n", True,
     "discriminators"),
    ("discriminator-system-exit-code",
     "def emit(state, value):\n    if _system_exit_code(value)[0]:\n        state.lost = True\n", True,
     "discriminators"),
    ("discriminator-short-circuit-operand",
     "def emit(state, value):\n    state.flag = state.ok and hasattr(value, 'code') and state.items.append(1)\n", True,
     "discriminators"),
    ("discriminator-pure-value-selection-is-allowed",
     "def emit(value):\n    reason = 'a' if hasattr(value, 'code') else 'b'\n", False, None),
    ("hasattr-other-name-is-not-a-discriminator",
     "def emit(state):\n    if hasattr(state, 'items'):\n        state.lost = True\n", False, None),
    ("identity-between-objects-is-exempt",
     "def emit(state, exc: BaseException):\n    if exc is state.other:\n        state.lost = True\n", False,
     "identity_exempt"),
    ("identity-in-membership-comprehension-is-exempt",
     "def emit(state, exc: BaseException):\n    if any(item is exc for item in state.journal.non_general):\n"
     "        state.lost = True\n", False, "identity_exempt"),
    ("identity-comprehension-with-value-read-is-not-exempt",
     "def emit(state, exc: BaseException):\n    if any(item.code == 1 for item in state.journal.non_general):\n"
     "        state.lost = True\n", True, "journal"),
]


@pytest.mark.parametrize(("source", "expect_problem", "disabled"), [case[1:] for case in _KS_R19_CASES],
                         ids=[case[0] for case in _KS_R19_CASES])
def test_r19_02_sources_discriminators_and_identity_exemption(source, expect_problem, disabled):
    """R19-02：sink 回傳值、journal 屬性與 exception_type、判別式規則的反向樣本；identity 例外與 verdict 讀取的正例。
    每個樣本只由對應的規則抓到：停用該規則時回空（identity 例外相反：停用後才出現問題）。"""
    problems, _sites = _ks_branch_problems(source)
    assert bool(problems) is expect_problem, problems
    if disabled == "identity_exempt":
        assert _ks_branch_problems(source, identity_exempt=False)[0]
    elif disabled is not None:
        rules = (disabled,) if isinstance(disabled, str) else disabled
        assert _ks_branch_problems(source, **{rule: False for rule in rules})[0] == []
        if len(rules) > 1:  # 兩條規則各自都能抓到：只停用其中一條仍有問題
            assert all(_ks_branch_problems(source, **{rule: False})[0] for rule in rules)


def test_r19_02_source_registries_match_the_product_ast():
    """R19-02：三類來源的登錄表與產品 AST 核對。journal 屬性必須真的存在於 `_EventJournal`；`exception_type` 必須
    是事件列的欄位；回傳事件列的 sink 必須存在且有 return；登錄為值函式的 property 必須是唯讀 property 且
    沒有狀態寫入。"""
    tree = ast.parse(Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8"))
    journal = next(node for node in ast.walk(tree) if isinstance(node, ast.ClassDef) and node.name == "_EventJournal")
    members = {item.name for item in journal.body if isinstance(item, ast.FunctionDef)}
    members |= {item.target.id for item in journal.body
                if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name)}
    assert set(_KS_JOURNAL_ATTRS) <= members, set(_KS_JOURNAL_ATTRS) - members
    row_keys = {key.value for node in ast.walk(journal) if isinstance(node, ast.Dict)
                for key in node.keys if isinstance(key, ast.Constant)}
    assert set(_KS_TYPED_ROW_KEYS) <= row_keys and set(_KS_PLAIN_ROW_KEYS) <= row_keys
    functions = {node.name: node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)}
    for name in _KS_SINK_RETURNS:
        assert name in _KS_SINKS and any(isinstance(node, ast.Return) and node.value is not None
                                         for node in ast.walk(functions[name])), name
    for name in _KS_VALUE_PROPERTIES:
        assert name in _KS_VALUE_FUNCTIONS and name in members
        function = next(item for item in journal.body if isinstance(item, ast.FunctionDef) and item.name == name)
        assert any(isinstance(deco, ast.Name) and deco.id == "property" for deco in function.decorator_list), name
        assert _ks_value_function_problems(function, _KS_VALUE_FUNCTIONS) == [], name


def test_r18_01_value_function_registry_matches_the_product_ast():
    """R18-01：登錄的值函式必須存在於產品，且沒有狀態寫入；登錄的產品型別必須是 Exception 子類；sink 必須存在。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    functions = {node.name: node for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))}
    for name, reason in {**_KS_VALUE_FUNCTIONS, **_KS_SINKS}.items():
        assert name in functions and reason.strip(), name
    for name in _KS_VALUE_FUNCTIONS:
        assert _ks_value_function_problems(functions[name], _KS_VALUE_FUNCTIONS) == [], name
    for name in _KS_ORDINARY_TYPES:
        assert issubclass(getattr(ab_runner, name), Exception), name
    # 值函式若出現狀態寫入，就不再被登錄豁免。
    impure = ast.parse("def f(exc):\n    state.x = 1\n    return 1\n").body[0]
    assert _ks_value_function_problems(impure, {"f": ""})


class _SeqScan(_LineScan):
    """R18-03：依序注入多個中斷。每個步驟是 (qualname 結尾, 行原文, 例外)；該行在前一個注入之後第一次到達時、
    在該行執行之前拋出。例外由 trace 函式拋出後 CPython 會解除 settrace，所以驅動迴圈的 handler 呼叫
    `_record_interrupt` 登記之後，比照 `_DoubleScan.record_hook` 重新安裝追蹤。"""

    def __init__(self, steps, *, output_dir=None):
        super().__init__(output_dir=output_dir)
        self.steps = list(steps)
        self.next_step = 0
        self.fired = []

    def _local(self, frame, event, _arg):
        if event != "line" or self.next_step >= len(self.steps):
            return self._local
        suffix, text, exception = self.steps[self.next_step]
        if frame.f_code.co_qualname.endswith(suffix) and _line_text(frame.f_lineno) == text:
            self.next_step += 1
            self.fired.append((frame.f_code.co_qualname, frame.f_lineno))
            if self.next_step == len(self.steps):
                self.injected = True
            raise exception
        return self._local

    def record_hook(self, original):
        def record(state, exc, point, *args, **kwargs):
            caller = sys._getframe(1)
            result = original(state, exc, point, *args, **kwargs)
            if caller.f_code.co_qualname == "run_ab" and self.next_step < len(self.steps):
                sys.settrace(self._global)
                caller.f_trace = self._local
            return result

        return record


def _r18_03_run_sequence(tmp_path, monkeypatch, steps, scenario="all-pass"):
    """依序注入 steps；回傳 (被重拋的例外, 報告或 None, journal 事件, 已觸發的行)。"""
    with monkeypatch.context() as patch:
        env, flags, _calls, captured = _scan_prepare(tmp_path, patch, scenario)
        scan = _SeqScan(steps, output_dir=tmp_path / "out")
        patch.setattr(ab_runner, "_record_interrupt", scan.record_hook(ab_runner._record_interrupt))
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 檢查出口物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        report_path = tmp_path / "out" / "ab-report.json"
        report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.is_file() else None
        events = list(captured["state"].journal.events) if "state" in captured else []
        assert scan.next_step == len(steps), (scan.fired, steps)
        return outcome.get("raised"), report, events, scan.fired


_R18_03_EXIT_REPAIR = (".common_exit", 'exit_done.add("repair")')
_R18_03_EXIT_BACKFILL = (".common_exit", 'exit_done.add("backfill")')
_R18_03_EXIT_SEAL = (".common_exit", 'exit_done.add("seal")')


@_settrace_only
@pytest.mark.parametrize("second", ["K", "S"])
def test_r18_03_common_exit_escaping_once_or_twice_still_leaves_a_report(tmp_path, monkeypatch, second):
    """R18-03（審查者 M7）：共同出口不受 guard 保護的行被打斷而逸出到驅動迴圈一次、兩次後，仍要有報告。
    設計 §5：共同出口重新進入最多兩次，所以第二次逸出（exit_reentries == 2）後仍會再進入共同出口並寫出報告；
    重拋的是第一個中斷。"""
    first = KeyboardInterrupt("r18-03 first")
    second_exc = SystemExit(13) if second == "S" else KeyboardInterrupt("r18-03 second")
    for count, steps in ((1, [(*_R18_03_EXIT_REPAIR, first)]),
                         (2, [(*_R18_03_EXIT_REPAIR, first), (*_R18_03_EXIT_BACKFILL, second_exc)])):
        case = tmp_path / f"escapes-{count}"
        case.mkdir()
        raised, report, events, fired = _r18_03_run_sequence(case, monkeypatch, steps)
        assert raised is first, (count, raised)
        assert report is not None, (count, fired)
        assert report["verdict"] != "PASS", count
        assert sum(1 for event in events if event["point"] == "run.common_exit") == count, (count, fired)
        assert any(event["exception_type"] == "KeyboardInterrupt" and event["kind"] in {"exception", "exception_backfill"}
                   for event in report["events"]), count


@_settrace_only
def test_r18_03_common_exit_third_escape_stops_reentering_and_reraises_the_first_interrupt(tmp_path, monkeypatch):
    """R18-03：共同出口逸出第三次的結果。設計 §5「重新進入最多兩次」：第三次逸出時 exit_reentries == 3 > 2，
    驅動迴圈把階段設為 done，不再進入共同出口，改由出口規則結束：重拋原始中斷清單中最早的原物件（第一個 K），
    不會無限重入。三次中斷屬收斂條件 8 之外，所以不要求有報告；只驗證重新進入被截斷在三次共同出口呼叫以內、
    且重拋第一個中斷。"""
    first = KeyboardInterrupt("r18-03 first")
    steps = [(*_R18_03_EXIT_REPAIR, first), (*_R18_03_EXIT_BACKFILL, SystemExit(14)),
             (*_R18_03_EXIT_SEAL, KeyboardInterrupt("r18-03 third"))]
    raised, _report, events, fired = _r18_03_run_sequence(tmp_path, monkeypatch, steps)
    assert raised is first, raised
    assert sum(1 for event in events if event["point"] == "run.common_exit") == 3, fired


@_settrace_only
@pytest.mark.parametrize("deferred_line", ["if not output_secured:", 'if phase == "secure":'])
def test_r18_03_interrupt_after_secured_in_the_deferred_processing_still_leaves_a_report(
    tmp_path, monkeypatch, deferred_line,
):
    """R18-03（審查者 M1 的情境）：第一個 K 打在 `secure_output` 的 `return output_secured`（輸出目錄已 SECURED），
    第二個中斷 S 落在驅動迴圈延後處理的判斷行：因為已 SECURED，必須進共同出口並寫出報告。"""
    first = KeyboardInterrupt("r18-03 secured")
    steps = [(".secure_output", "return output_secured", first), ("run_ab", deferred_line, SystemExit(15))]
    raised, report, _events, fired = _r18_03_run_sequence(tmp_path, monkeypatch, steps)
    assert raised is first, (raised, fired)
    assert report is not None, fired
    assert report["verdict"] != "PASS"


def test_r18_03_deferred_registry_matches_the_product_ast():
    """R18-03：延後處理登錄表以 AST 核對：handler 本體單一登記敘述、起點與終點錨點在產品中存在且唯一；
    驅動迴圈不再列為無視窗；停止行涵蓋三個階段呼叫與迴圈的 break。"""
    handlers = _baseexception_handlers()
    assert _hscan_deferred_problems(_HSCAN_DEFERRED, handlers) == []
    assert _hscan_no_window_problems(_HSCAN_NO_WINDOW, handlers) == []
    driver = ("run_ab", "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)", 1)
    assert driver in _HSCAN_DEFERRED and driver not in _HSCAN_NO_WINDOW
    handler = next(item for item in handlers if item["locator"] == driver)
    stop_lines = _hscan_deferred_stop_lines(handler)
    texts = {_line_text(line) for line in stop_lines}
    assert {"secure_output()", "main_flow()", "common_exit()", "break"} <= texts, texts
    # 反向樣本：無視窗與延後處理同時登錄、缺理由、終點錨點消失，都必須被抓到。
    assert _hscan_no_window_problems({driver: "x"}, handlers)
    assert _hscan_deferred_problems({driver: {**_HSCAN_DEFERRED[driver], "reason": " "}}, handlers)
    assert _hscan_deferred_problems(
        {driver: {**_HSCAN_DEFERRED[driver], "end_texts": ("no_such_stage()",)}}, handlers)
    assert _hscan_deferred_problems({("run_ab", "x", 1): _HSCAN_DEFERRED[driver]}, handlers)


@_settrace_only
def test_r18_03_driver_deferred_window_is_nonempty_and_covers_the_deferred_lines(tmp_path, monkeypatch):
    """R18-03：驅動迴圈有延後處理視窗：入口是共同出口不受 guard 保護的行；視窗含 `if caught:` 區塊的每一行
    （取出逸出例外、判斷 SECURED、入冊 run.common_exit、計算重新進入次數）直到下一個階段呼叫。"""
    handlers = _baseexception_handlers()
    handler = next(item for item in handlers if item["locator"] in _HSCAN_DEFERRED)
    entries, _tried = _hscan_find_entries(tmp_path / "entries", monkeypatch, handler, {})
    assert entries, "驅動迴圈沒有可達入口"
    texts = set()
    for _scenario, _key, window in entries:
        assert window, "延後處理視窗為空"
        texts |= {_line_text(key[1]) for key in window if key[0] == "run_ab"}
    assert {"escaped = caught.pop()", "if not output_secured:", "exit_reentries += 1", "if exit_reentries > 2:",
            "common_exit()"} <= texts, sorted(texts)


def test_r17_a31_no_window_registry_matches_the_handler_shape():
    """A-31：無視窗登錄表的 AST 核對：登錄與「本體只有一個登記敘述」的形狀雙向一致。"""
    handlers = _baseexception_handlers()
    assert _hscan_no_window_problems(_HSCAN_NO_WINDOW, handlers) == []
    sample = [{"locator": ("f", "_record_interrupt(a)", 1), "first": (3, 3), "body": (3, 3),
               "text": "_record_interrupt(a)"},
              {"locator": ("f", "_record_interrupt(b)", 1), "first": (6, 6), "body": (6, 8),
               "text": "_record_interrupt(b)"}]
    assert _hscan_no_window_problems({}, sample), "形狀相符卻未登錄必須回報"
    assert _hscan_no_window_problems({sample[1]["locator"]: "x"}, sample), "本體有後續敘述不得登錄為無視窗"
    assert _hscan_no_window_problems({sample[0]["locator"]: " "}, sample), "缺理由必須回報"
    assert _hscan_no_window_problems({sample[0]["locator"]: "x"}, sample) == []


# ---- A-22：排除清單綁定具體違反 -----------------------------------------------------------------------------


def test_r17_a22_exclusion_filters_only_the_bound_violation(tmp_path):
    """A-22：同一格同時有一條合法的限制違反與一條無關違反，只能排除前者；前提不成立就一條都不排除。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    run_ab = next(node for node in ast.walk(ast.parse(source))
                  if isinstance(node, ast.FunctionDef) and node.name == "run_ab")
    span = (run_ab.lineno, run_ab.end_lineno)
    lineno = next(number for number in range(span[0], span[1] + 1) if _line_text(number) == 'phase = "main"')
    locator = _line_locator("run_ab", lineno, span)
    exclusions = [("tools/stage3/ab_runner.py", *locator, "已知限制二", "合成排除列")]
    bindings = {locator: ("6", "holds")}
    premises = {"holds": lambda facts: facts.get("ok", False), "never": lambda facts: False}
    found = ["6:rename 前的中斷留下 PASS 報告", "3:沒有報告卻沒有拋出例外"]
    remaining, excluded = _scan_split_excluded("run_ab", lineno, span, found, {"ok": True},
                                               exclusions=exclusions, bindings=bindings, premises=premises)
    assert (remaining, excluded) == (["3:沒有報告卻沒有拋出例外"], ["6:rename 前的中斷留下 PASS 報告"])
    remaining, excluded = _scan_split_excluded("run_ab", lineno, span, found, {"ok": False},
                                               exclusions=exclusions, bindings=bindings, premises=premises)
    assert (remaining, excluded) == (found, []), "事件前提不成立時不得排除"
    other = next(number for number in range(span[0], span[1] + 1)
                 if number != lineno and _line_text(number) == "phase = \"exit\"")
    remaining, excluded = _scan_split_excluded("run_ab", other, span, found, {"ok": True},
                                               exclusions=exclusions, bindings=bindings, premises=premises)
    assert (remaining, excluded) == (found, []), "不同位置不得套用排除"
    unbound = _scan_split_excluded("run_ab", lineno, span, found, {"ok": True}, exclusions=exclusions,
                                   bindings={}, premises=premises)
    assert unbound == (found, []), "沒有綁定的排除列不得排除任何違反"


def test_r17_a22_registered_premises_are_verifiable_from_facts(tmp_path):
    """A-22：事件前提由注入當下收集的事實判斷，不憑位置。"""
    assert _SCAN_PREMISES["report_renamed_before_injection"]({"renamed_at_injection": True})
    assert not _SCAN_PREMISES["report_renamed_before_injection"]({"renamed_at_injection": False})
    assert not _SCAN_PREMISES["tmp_residue_present"]({"output_dir": tmp_path})
    (tmp_path / "ab-report.json.1234.tmp").write_text("x", encoding="utf-8")
    assert _SCAN_PREMISES["tmp_residue_present"]({"output_dir": tmp_path})


_A22_ROW = ("tools/stage3/ab_runner.py", "run_ab", "x = 1", 1, "已知限制二", "理由")
_A22_ROW_ONE = (*_A22_ROW[:4], "已知限制一", "理由")
_A22_ROW_THREE = (*_A22_ROW[:4], "已知限制三", "理由")
_A22_KEY = ("run_ab", "x = 1", 1)


@pytest.mark.parametrize(
    ("entries", "bindings", "expect_problem"),
    [
        ([], {}, False),
        ([_A22_ROW], {_A22_KEY: ("6", "tmp_residue_present")}, True),
        ([_A22_ROW], {_A22_KEY: ("6", "report_renamed_before_injection")}, False),
        ([_A22_ROW], {_A22_KEY: ("3", "report_renamed_before_injection")}, False),
        ([_A22_ROW_THREE], {_A22_KEY: ("5", "tmp_residue_present")}, False),
        ([_A22_ROW_THREE], {_A22_KEY: ("5", "report_renamed_before_injection")}, True),
        ([_A22_ROW_ONE], {_A22_KEY: ("2", "report_renamed_before_injection")}, True),
        ([_A22_ROW_ONE], {_A22_KEY: ("3", "tmp_residue_present")}, True),
        ([_A22_ROW], {}, True),
        ([_A22_ROW], {("run_ab", "x = 1", 1): ("5", "tmp_residue_present")}, True),
        ([_A22_ROW], {("run_ab", "x = 1", 1): ("6", "no_such_premise")}, True),
        ([], {("run_ab", "x = 1", 1): ("6", "tmp_residue_present")}, True),
        ([(*_A22_ROW[:5], " ")], {("run_ab", "x = 1", 1): ("6", "tmp_residue_present")}, True),
    ],
    ids=["empty-table", "mismatched-premise-limit-two", "matched-limit-two-invariant-6",
         "matched-limit-two-invariant-3", "matched-limit-three", "mismatched-premise-limit-three",
         "limit-one-closed-invariant-2", "limit-one-closed-invariant-3-premise-mismatch",
         "unbound-row", "invariant-outside-limit", "unknown-premise", "orphan-binding", "blank-reason"],
)
def test_r17_a22_exclusion_rows_must_be_bound_to_invariant_limit_and_premise(entries, bindings, expect_problem):
    """A-22／A-27：排除列的格式核對（每列綁定不變式、已知限制與事件前提）；現有表也必須通過。"""
    problems = _scan_exclusion_format_problems(entries, bindings, _SCAN_LIMIT_INVARIANTS, _SCAN_PREMISES,
                                               _SCAN_LIMIT_PREMISES)
    assert bool(problems) is expect_problem, problems


def test_r17_a22_product_exclusion_table_is_bound():
    problems = _scan_exclusion_format_problems(_SCAN_EXCLUSIONS, _SCAN_EXCLUSION_BINDINGS,
                                               _SCAN_LIMIT_INVARIANTS, _SCAN_PREMISES, _SCAN_LIMIT_PREMISES)
    assert problems == []
    assert set(_SCAN_LIMIT_INVARIANTS) == _KNOWN_LIMITS
    # 擁有者 2026-12-06 核准的 A-22 收緊版：限制一在兩張表都是空集合；限制二、三的不變式與前提固定。
    assert set(_SCAN_LIMIT_PREMISES) == _KNOWN_LIMITS
    assert _SCAN_LIMIT_INVARIANTS["已知限制一"] == set() and _SCAN_LIMIT_PREMISES["已知限制一"] == set()
    assert _SCAN_LIMIT_INVARIANTS["已知限制二"] == {"3", "6"}
    assert _SCAN_LIMIT_PREMISES["已知限制二"] == {"report_renamed_before_injection"}
    assert _SCAN_LIMIT_INVARIANTS["已知限制三"] == {"5"}
    assert _SCAN_LIMIT_PREMISES["已知限制三"] == {"tmp_residue_present"}
    assert "verified_fail_before_injection" not in _SCAN_PREMISES


# ---- A-25：情境矩陣的獨立契約 -------------------------------------------------------------------------------
#
# 設計 §3.9 之後的掃描情境共七個（全 PASS、單側已核實產品 FAIL、比較區 safety FAIL、依賴拋 G、cleanup 失敗、
# 報告第 1 次寫入失敗，以及列冊與 cleanup 第一次正常返回違規）。契約表與 _SCAN_SCENARIOS 分開維護：
# 名稱必須一一對應，而且每個情境的刺激必須在記錄階段產生契約寫明的事實。


def _a25_has(events, **match):
    return any(all(event.get(key) == value for key, value in match.items()) for event in events)


_SCAN_SCENARIO_CONTRACT = {
    "all-pass": ("全 PASS：結果 PASS，沒有 FAIL／INFRA_ERROR／ABORTED 事件",
                 lambda f: f.result.verdict == "PASS" and not any(
                     event.get("verdict") in {"FAIL", "INFRA_ERROR", "ABORTED"} for event in f.events)),
    "side-product-fail": ("單側已核實產品 FAIL：B 側 collect_findings 有 FAIL finding",
                          lambda f: _a25_has(f.events, kind="finding", verdict="FAIL", side="B",
                                             point="side.collect_findings")),
    "comparison-safety-fail": ("比較區 safety FAIL：diff_l15 有 FAIL finding",
                               lambda f: _a25_has(f.events, kind="finding", verdict="FAIL",
                                                  point="round.diff_l15")),
    "dependency-g": ("依賴拋 G：round.combine 有 RuntimeError 的 exception 事件",
                     lambda f: _a25_has(f.events, kind="exception", point="round.combine",
                                        exception_type="RuntimeError")),
    "cleanup-failure": ("cleanup 失敗：B 側 side.cleanup 有 OSError 的 exception 事件，且有 cleanup_result derived 事件",
                        lambda f: _a25_has(f.events, kind="exception", point="side.cleanup", side="B",
                                           exception_type="OSError")
                        and _a25_has(f.events, kind="derived", point="side.cleanup_result", side="B")),
    "saved-return-violation": ("記錄階段觀察到已保存的列冊違規與 cleanup 違規：兩個 value 事件都是 INFRA_ERROR，"
                               "且兩個依賴都被呼叫",
                               lambda f: _a25_has(f.events, kind="value", point="side.cleanup_result",
                                                  verdict="INFRA_ERROR")
                               and _a25_has(f.events, kind="value", point="run.output_inventory",
                                            verdict="INFRA_ERROR")
                               and bool(getattr(f.env, "_r16_saved_return_calls", {}).get("run.output_inventory"))
                               and bool(getattr(f.env, "_r16_saved_return_calls", {}).get("side.cleanup"))),
    "report-first-write-fails": ("報告第 1 次寫入失敗：attempt 1 的 report_atomic_write 有 exception 事件，之後有第 2 次嘗試",
                                 lambda f: _a25_has(f.events, kind="exception", point="run.report_atomic_write",
                                                    attempt=1)
                                 and _a25_has(f.events, point="run.report_build", attempt=2)),
}


def _a25_facts(tmp_path, monkeypatch, scenario):
    with monkeypatch.context() as patch:
        env, flags, _calls, captured = _scan_prepare(tmp_path, patch, scenario)
        result = _run(tmp_path, env)
        _scan_remove_leaked_run_dirs(flags["instances"])
        return SimpleNamespace(env=env, result=result, events=list(captured["state"].journal.events))


def test_r17_a25_contract_and_scenario_matrix_are_one_to_one():
    assert len(_SCAN_SCENARIO_CONTRACT) == 7
    assert set(_SCAN_SCENARIO_CONTRACT) == set(_SCAN_SCENARIOS)
    assert not (set(_SCAN_SCENARIOS) & set(_HSCAN_SCENARIOS))


@pytest.mark.parametrize("name", list(_SCAN_SCENARIO_CONTRACT))
def test_r17_a25_each_contracted_scenario_exists_in_the_matrix(name):
    """A-25：刪除任一情境，對應的這一格獨立變紅。"""
    assert name in _SCAN_SCENARIOS, name
    assert callable(_SCAN_SCENARIOS[name])


@pytest.mark.parametrize("name", list(_SCAN_SCENARIO_CONTRACT))
def test_r17_a25_each_scenario_stimulus_produces_its_contracted_fact(tmp_path, monkeypatch, name):
    """A-25：讓某情境的刺激失效，對應的這一格獨立變紅（記錄階段沒有產生契約寫明的事實）。"""
    facts = _a25_facts(tmp_path, monkeypatch, name)
    description, predicate = _SCAN_SCENARIO_CONTRACT[name]
    assert predicate(facts), description


def test_r17_a25_contract_predicates_discriminate_between_scenarios(tmp_path, monkeypatch):
    """反向對照：全 PASS 的事實不得滿足其他六個情境的契約（避免恆真的判斷）。"""
    facts = _a25_facts(tmp_path, monkeypatch, "all-pass")
    satisfied = [name for name, (_text, predicate) in _SCAN_SCENARIO_CONTRACT.items() if predicate(facts)]
    assert satisfied == ["all-pass"], satisfied


# ---- A-27：各規則的獨立反向樣本 -----------------------------------------------------------------------------


@pytest.mark.parametrize("invariant", range(1, 11))
def test_r17_a27_invariant_sample_reports_only_its_own_invariant(tmp_path, invariant):
    """每條不變式的違反樣本只回報它自己的代碼，停用某條時只有它的專屬格會紅。"""
    violations = _scan_invariant_sample_violations(tmp_path, invariant)
    assert violations and all(item.startswith(f"{invariant}:") for item in violations), violations


_R18_04_IMPORT = "from tools.stage3 import dut_state\n\n\n"


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        (_R18_04_IMPORT + "def run(progress):\n    progress.seq = dut_state.fresh_instance()\n", False),
        (_R18_04_IMPORT + "def run(progress):\n    progress.x = mark(1)\n", True),
        (_R18_04_IMPORT + "def run(progress):\n    progress.seq = dut_state.fresh_instance()['seq']\n", True),
        (_R18_04_IMPORT + "def run(progress, xs):\n    progress.found = [dut_state.fresh_instance() for x in xs]\n", True),
        # 登錄列：原文完全相符才豁免；改寫（加下標、M6 形狀）就不再豁免。
        ("def _jsonable(value):\n    projected = {}\n    for key, item in value:\n"
         "        projected[str(key)] = _jsonable(item)\n", False),
        ("def _jsonable(value):\n    projected = {}\n    for key, item in value:\n"
         "        projected[str(key)] = _jsonable(item)['x']\n", True),
        ("def other(value):\n    projected = {}\n    for key, item in value:\n"
         "        projected[str(key)] = _jsonable(item)\n", True),
    ],
    ids=["dependency-direct", "non-dependency-call", "subscript-of-call", "comprehension",
         "registered-exact", "registered-rewritten-subscript", "registered-other-owner"],
)
def test_r18_04_atomic_exemption_requires_a_dependency_call_or_a_registered_statement(source, expected):
    """R18-04：豁免只給「值節點就是依賴呼叫」或登錄表原文相符的單一狀態變更；其餘單點違反各自被抓到。"""
    assert bool(_purity_violations(source)) is expected, _purity_violations(source)


def test_r18_04_registered_statement_still_gets_the_comprehension_multiplicity_check():
    """R18-04：豁免成立（登錄列）時仍做推導式倍數檢查：依賴呼叫在推導式元素內會執行多次，必須違反；
    放在第一層 iterable（只求值一次）則不違反。"""
    head = "from tools.stage3 import dut_state\n\n\ndef f(x, ys):\n"
    many = head + '    x["a"] = [dut_state.fresh_instance() for y in ys]\n'
    once = head + '    x["a"] = [y for y in dut_state.cleanup_instance(ys)]\n'
    for source, expected in ((many, True), (once, False)):
        text = " ".join(source.splitlines()[-1].split())
        registry = {("f", text): (_C_SINGLE_PURE, "x")}
        model = _PurityModel(ast.parse(source), source, module_loader=_purity_module_loader)
        violations, _allowed = model.chaining_violations(
            _PURE_CALL_REASONS, _PURE_METHOD_RECEIVER_REASONS, _MUTATING_METHOD_NAMES, _EXTERNAL_CALL_ROOTS,
            _ALLOWED_SIDE_EFFECT_CHAINING, registry=registry,
        )
        assert bool(violations) is expected, (source, violations)


def test_r18_04_single_state_registry_matches_the_product_ast():
    """R18-04：登錄表固定 11 列（新增列必須改這個數字）；每列在產品中恰好出現一次，單一 Assign、恰一個狀態位置，
    值內沒有入冊或狀態原語；反向樣本：值內含入冊原語、命中 0 次、多於一個狀態位置都必須被抓到。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    assert len(_SINGLE_STATE_CHANGE_REGISTRY) == 11
    assert _single_state_registry_problems(_SINGLE_STATE_CHANGE_REGISTRY, tree, source) == []
    row = (_C_SINGLE_PURE, "x")
    bad = 'def f(state, x):\n    x["a"] = _emit_exception(state)\n'
    assert _single_state_registry_problems({("f", 'x["a"] = _emit_exception(state)'): row}, ast.parse(bad), bad)
    method = 'def f(progress, x):\n    x["a"] = progress.thing()\n'
    assert _single_state_registry_problems({("f", 'x["a"] = progress.thing()'): row}, ast.parse(method), method)
    assert _single_state_registry_problems({("f", "y = 1"): row}, ast.parse(bad), bad)
    two = 'def f(x):\n    x["a"] = x["b"] = 1\n'
    assert _single_state_registry_problems({("f", 'x["a"] = x["b"] = 1'): row}, ast.parse(two), two)


def test_r18_04_guard_results_are_saved_in_a_separate_statement():
    """R18-04：`guard(...)` 的返回值先以區域名稱接收、下一行再存入 nonlocal（第 14 輪：不把兩步塞進同一個敘述）；
    合回一個敘述時守門必須報違反。"""
    merged = ("def common_exit():\n    nonlocal inventory_interrupt\n"
              "    inventory_interrupt = guard('run.common_exit', record_inventory)\n")
    violations = _purity_violations(merged)
    assert violations, "合併的 guard 接收必須違反"
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    assert "inventory_interrupt = guard(" not in source and "inventory_call_interrupt = guard(" not in source


@pytest.mark.parametrize(
    ("source", "expected"),
    [("a = 1; b = 2\n", True), ("if x: y = 1\n", True), ("a = 1\nb = 2\n", False),
     ("def f():\n    return 1\n", False)],
    ids=["semicolon", "single-line-compound", "two-lines", "function"],
)
def test_r17_a27_one_statement_per_line_guard_rejects_synthetic_samples(source, expected):
    """一行一敘述守門的合成樣本：分號與單行複合敘述必須被抓到。"""
    assert bool(_multi_statement_lines(source)) is expected


@pytest.mark.parametrize(
    ("source", "expected_kind"),
    [("def f():\n    x = g(\n        a); y = 1\n", "semicolon"),
     ("def f():\n    x = g(\n        a)\n    if (\n        c): y = 1\n", "body-on-header-line"),
     ("def f():\n    x = g(\n        a)\n    y = 1\n", None)],
    ids=["continuation-semicolon", "continuation-compound", "clean-continuation"],
)
def test_r18_02_statement_boundary_guard_rejects_continuation_samples(source, expected_kind):
    """R18-02：續行上的分號、續行上接複合敘述的本體，起始行不重複，仍要被守門抓到；乾淨的續行不誤報。"""
    assert not _multi_statement_lines(source)
    problems = _statement_boundary_problems(source)
    kinds = {kind for kind, _line in problems}
    if expected_kind is None:
        assert not problems, problems
    else:
        assert expected_kind in kinds, problems


def test_r17_a27_driver_or_exception_is_bound_to_owner_and_text():
    """副作用串接的 driver `or` 例外只對 run_ab 與該行原文成立；同文字換函式、或任意其他 `or` 都仍是違反。"""
    text = "_record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)"
    exact = f"def run_ab():\n    {text}\n"
    violations, allowed = _side_effect_chaining_violations(ast.parse(exact), exact)
    assert not violations and len(allowed) == 1, (violations, allowed)
    other_owner = f"def other():\n    {text}\n"
    violations, allowed = _side_effect_chaining_violations(ast.parse(other_owner), other_owner)
    assert violations and not allowed, (violations, allowed)
    other_text = "def run_ab():\n    _record_interrupt(state, exc, 'x') or other.append(exc)\n"
    violations, allowed = _side_effect_chaining_violations(ast.parse(other_text), other_text)
    assert violations and not allowed, (violations, allowed)


def test_r17_a27_handler_audit_table_check_rejects_synthetic_drift():
    """一般例外稽核表核對的合成樣本：未進表、表中孤兒、無效分類、刻意忽略缺證明測試都必須被抓到。"""
    row = ("f", "Exception", "return 1", 1)
    ignored = (*row, "刻意忽略", "理由", "test_r12_audit_exception_handler_table_matches_source")
    assert _exception_handler_table_problems([ignored], [row]) == []
    assert _exception_handler_table_problems([], [row]), "處理段未進表"
    assert _exception_handler_table_problems([ignored], []), "表中孤兒"
    assert _exception_handler_table_problems([(*row, "不存在的分類", "理由")], [row]), "無效分類"
    assert _exception_handler_table_problems([(*row, "刻意忽略", "理由", "no_such_test")], [row]), "缺證明測試"


def _r17_v1_emit_exception_pre_emit_lines():
    """AST：`_emit_exception` 內、`state.journal.emit(` 呼叫完成之前的所有行（含分支行與呼叫的續行）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    func = next(node for node in ast.walk(ast.parse(source))
                if isinstance(node, ast.FunctionDef) and node.name == "_emit_exception")
    emit = next(node for node in ast.walk(func) if isinstance(node, ast.Assign)
                and isinstance(node.value, ast.Call) and ast.get_source_segment(source, node.value.func)
                == "state.journal.emit")
    lines = set()
    for node in ast.walk(func):
        if isinstance(node, ast.stmt) and node.lineno < emit.lineno:
            lines.add(node.lineno)
    lines.update(range(emit.lineno, emit.end_lineno + 1))
    return func.name, lines, emit


@_settrace_only
@pytest.mark.parametrize("second", ["K", "S"])
def test_r17_v1_result_reduce_emit_interrupted_never_leaves_pass_report(tmp_path, monkeypatch, second):
    _r17_v1_result_reduce_cells(tmp_path, monkeypatch, "K", second)


@_settrace_only
@pytest.mark.parametrize("second", ["K", "S"])
def test_r18_01_result_reduce_emit_interrupted_with_s_first_never_leaves_pass_report(tmp_path, monkeypatch, second):
    """R18-01（審查者 M2）：同 R17-V1，但第一個中斷是 S。fallback 重放前的補記不得只對 K 生效；
    重拋第一個 S（code 12），且若有報告，verdict 不是 PASS，events 含 S 的 exception 或 exception_backfill 事件。"""
    _r17_v1_result_reduce_cells(tmp_path, monkeypatch, "S", second)


def _r17_v1_result_reduce_cells(tmp_path, monkeypatch, first_kind, second):
    """R17-V1：全 PASS 情境，第一個 K 讓 result_reduce handler 接住，第二個中斷打在 `_emit_exception` 的 emit
    完成之前（含 `event = state.journal.emit(` 與其續行）時，fallback 重放前必須補記 K：重拋第一個 K，
    且若有報告，verdict 不是 PASS，events 含 K 的 exception 或 exception_backfill 事件。"""
    handlers = [item for item in _baseexception_handlers()
                if item["qualname"] == "run_ab.<locals>.common_exit"
                and item["text"] == '_record_interrupt(state, exc, "run.result_reduce", attempt=report_attempt)']
    assert len(handlers) == 1, handlers
    handler = handlers[0]
    name, wanted, emit = _r17_v1_emit_exception_pre_emit_lines()
    record = _scan_record(tmp_path / "record", monkeypatch, "all-pass")
    first, last = handler["try"]
    key_k = next(key for key in record.keys if key[0] == handler["qualname"] and first <= key[1] <= last)
    (tmp_path / "window").mkdir()
    scan, _found = _hscan_run(tmp_path / "window", monkeypatch, "all-pass", handler, key_k, record=record, first=first_kind)
    assert scan.phase != "before", "第一個中斷未被 result_reduce handler 接住"
    targets = []
    for key in scan.window_keys:
        if key[0] == name and key[1] in wanted and key[:2] not in [item[:2] for item in targets]:
            targets.append(key)
    covered = {key[1] for key in targets}
    assert emit.lineno in covered and len(covered) >= 2, (covered, sorted(wanted))
    s_exc = SystemExit(11) if second == "S" else KeyboardInterrupt("second K")
    first_type = SystemExit if first_kind == "S" else KeyboardInterrupt
    for number, key_s in enumerate(targets):
        seen = {}

        def judge(flags, outcome, out_dir, seen=seen):
            seen["raised"] = outcome.get("raised")
            path = out_dir / "ab-report.json"
            seen["report"] = json.loads(path.read_text(encoding="utf-8")) if path.exists() else None

        cell = tmp_path / f"cell{number}"
        cell.mkdir()
        scan, found = _hscan_run(cell, monkeypatch, "all-pass", handler, key_k, key_s=(key_s[0], key_s[1]),
                                 record=record, before_judge=judge, s_exc=s_exc, first=first_kind)
        assert scan.injected_s, key_s
        assert found == [], (key_s, found)
        expected_first, _default = _hscan_first_exception(first_kind)
        assert type(seen["raised"]) is first_type and (
            str(seen["raised"]) == str(expected_first) and getattr(seen["raised"], "code", None)
            == getattr(expected_first, "code", None)), (key_s, seen)
        report = seen["report"]
        if report is not None:
            assert report["verdict"] != "PASS", key_s
            assert any(event.get("exception_type") == first_type.__name__
                       and event.get("kind") in {"exception", "exception_backfill"}
                       for event in report["events"]), key_s


def test_r17_v1_hscan_pass_scenario_entries_get_full_window_even_when_not_first_entry():
    """R17-V1（假入口資料，不跑產品）：全 PASS 情境的非第一入口也得到完整視窗；其他情境的非第一入口仍只抽 2 格；
    第一個入口維持完整視窗；關閉開關時全 PASS 的非第一入口回到抽樣。"""
    window = [("f", number, None) for number in range(1, 21)]
    kwargs = {"s_per_handler": None, "s_per_extra_entry": 2}
    # 第一入口在別的情境，全 PASS 是第二個入口：必須全視窗。
    assert _hscan_select_targets("h", 1, "all-pass", window, pass_full_window=True, **kwargs) == window
    # 其他情境的非第一入口仍只抽 2 格。
    assert len(_hscan_select_targets("h", 1, "dependency-g", window, pass_full_window=True, **kwargs)) == 2
    # 第一入口維持完整視窗。
    assert _hscan_select_targets("h", 0, "dependency-g", window, pass_full_window=True, **kwargs) == window
    # 開關關閉：全 PASS 的非第一入口抽樣。
    assert len(_hscan_select_targets("h", 1, "all-pass", window, pass_full_window=False, **kwargs)) == 2
    # 分片：index % n == i，30 個 handler 分 3 片恰好涵蓋一次。
    handlers = [{"locator": number} for number in range(30)]
    shards = [_hscan_shard_handlers(handlers, _hscan_parse_shard(f"{index}/3")) for index in range(3)]
    assert sorted(item["locator"] for part in shards for item in part) == list(range(30))
    assert [item["locator"] for item in shards[1]] == list(range(1, 30, 3))
    assert _hscan_parse_shard(None) == (0, 1)
    for bad in ("3/3", "x", "1/0", "-1/3"):
        with pytest.raises(ValueError):
            _hscan_parse_shard(bad)


# ---- 第 18 輪（已知限制五／A09）：驅動迴圈最外層的回邊與離開點，與 A09 判定修正 ------------------------------


_R18_L5_DRIVER = next(iter(_KNOWN_LIMIT_FIVE))
_R18_L5_FIRSTS = {"pre": (".secure_output", 'report_path = output / "ab-report.json"'),
                  "post": (".secure_output", "return output_secured")}
_R18_L5_RECORDS = {}


def _r18_l5_handler(source=None):
    handlers = _baseexception_handlers(source)
    return next(item for item in handlers if item["locator"] == _R18_L5_DRIVER)


def _r18_l5_record(tmp_path, monkeypatch, scenario):
    """固定格共用的記錄（只讀 keys 與 proof_at_key），同一行程內每個情境只記錄一次。"""
    if scenario not in _R18_L5_RECORDS:
        _R18_L5_RECORDS[scenario] = _scan_record(tmp_path / f"l5-record-{scenario}", monkeypatch, scenario)
    return _R18_L5_RECORDS[scenario]


def _r18_l5_independent_lines(source):
    """與產品登錄函式不同的求法（遞迴下降、明確停在巢狀迴圈與函式）：{While 標頭行, Try 行} 加迴圈自己的 break 行。"""
    tree = ast.parse(source)
    function = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "run_ab")
    loops = [node for node in ast.walk(function) if isinstance(node, ast.While)
             and "_DRIVER_POINTS[phase]" in ast.get_source_segment(source, node)
             and not any(isinstance(inner, ast.While) and inner is not node
                         and "_DRIVER_POINTS[phase]" in ast.get_source_segment(source, inner)
                         for inner in ast.walk(node))]
    assert len(loops) == 1, loops
    loop = loops[0]
    found = {loop.lineno}

    def descend(statements):
        for statement in statements:
            if isinstance(statement, ast.Break):
                found.add(statement.lineno)
            elif isinstance(statement, (ast.While, ast.For, ast.AsyncFor, ast.FunctionDef, ast.AsyncFunctionDef,
                                        ast.ClassDef)):
                continue
            else:
                for field in ("body", "orelse", "finalbody"):
                    descend(getattr(statement, field, []))
                for clause in getattr(statement, "handlers", []):
                    descend(clause.body)
                for case in getattr(statement, "cases", []):
                    descend(case.body)

    for statement in loop.body:
        if isinstance(statement, ast.Try):
            found.add(statement.lineno)
    descend(loop.body)
    return found


def _r18_l5_targets():
    """固定格的第二個注入行：迴圈回邊、迴圈本體 try、預安全路徑的 break、`phase = "done"` 之後的最後一個 break。"""
    handler = _r18_l5_handler()
    source, loop = _hscan_deferred_loop(handler)
    guard = next(node for node in ast.walk(loop) if isinstance(node, ast.If)
                 and ast.get_source_segment(source, node.test) == "not output_secured")
    pre_breaks = [node.lineno for node in _hscan_deferred_breaks(guard)]
    done_breaks = [node.lineno for node in loop.body[0].body if isinstance(node, ast.Break)]
    assert len(pre_breaks) == 1 and len(done_breaks) == 1, (pre_breaks, done_breaks)
    return {"while": loop.lineno, "try": loop.body[0].lineno, "break-pre": pre_breaks[0], "break-done": done_breaks[0]}


def _r18_l5_run_cell(tmp_path, monkeypatch, first_kind, key_k, key_s, scenario="all-pass"):
    """跑一格驅動 handler 的雙注入；回傳 (scan, 違反, 看到的事實, 第二個注入物件)。"""
    record = _r18_l5_record(tmp_path, monkeypatch, scenario)
    _first, second = _hscan_first_exception(first_kind)
    seen = {}

    def judge(flags, outcome, out_dir):
        seen["raised"] = outcome.get("raised")
        seen["returned"] = "result" in outcome
        path = out_dir / "ab-report.json"
        seen["report"] = json.loads(path.read_text(encoding="utf-8")) if path.exists() else None
        seen["flags"] = dict(flags)

    cell = tmp_path / "l5-cell"
    cell.mkdir()
    scan, found = _hscan_run(cell, monkeypatch, scenario, _r18_l5_handler(), key_k, key_s=key_s, record=record,
                             before_judge=judge, s_exc=second, first=first_kind)
    return scan, found, seen, second


def _r18_l5_first_key(tmp_path, monkeypatch, where):
    suffix, text = _R18_L5_FIRSTS[where]
    record = _r18_l5_record(tmp_path, monkeypatch, "all-pass")
    return next(key for key in record.keys if key[0].endswith(suffix) and _line_text(key[1]) == text)


_R18_L5_RAISED_2 = "2:重拋的不是注入物件"
_R18_L5_NO_REPORT_8 = "8:SECURED 後未嘗試報告"


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
@pytest.mark.parametrize("first_where, second_where", [
    ("pre", "while"), ("pre", "try"), ("pre", "break-pre"), ("post", "while"), ("post", "try"),
])
def test_r18_l5_second_interrupt_at_driver_outermost_lines_is_judged_by_the_weakened_conditions(
    tmp_path, monkeypatch, first_where, second_where, first_kind,
):
    """已知限制五固定子集（K→S、S→K × 第一個中斷在 SECURED 前／後 × 第二個中斷落在回邊 `while True:`、迴圈本體 `try:`、
    預安全路徑的 `break`，後者只在第一個中斷發生於 SECURED 前可達）。被豁免的違規必須確實出現
    （證明格有打到：第二個物件逸出 run_ab、SECURED 後沒有報告），弱化條件（L5 正向斷言與其餘不變式）全部成立。"""
    key_k = _r18_l5_first_key(tmp_path, monkeypatch, first_where)
    line = _r18_l5_targets()[second_where]
    scan, found, seen, second = _r18_l5_run_cell(tmp_path, monkeypatch, first_kind, key_k, ("run_ab", line))
    assert scan.injected_s, (first_where, second_where)
    assert found == [], found
    assert seen["raised"] is second and not seen["returned"], seen
    expected = {_R18_L5_RAISED_2} if first_where == "pre" else {_R18_L5_RAISED_2, _R18_L5_NO_REPORT_8}
    assert set(scan.l5_exempted) == expected, scan.l5_exempted
    assert seen["report"] is None, seen["report"]
    assert seen["flags"].get("secured_at_injection") is (first_where == "post")


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
@pytest.mark.parametrize("entry", ["secured-return", "common-exit-repair"])
def test_r18_l5_done_break_is_unreachable_within_a_double_injection_window(tmp_path, monkeypatch, entry, first_kind):
    """`phase = "done"` 之後的最後一個 break 在 SECURED 之後到不了（雙注入視窗內）：正常路徑的視窗到共同出口的
    `common_exit()` 呼叫為止（停止行），要走到那個 break 只能是共同出口第三次逸出（`exit_reentries > 2`），
    需要三個中斷，超出雙注入。此格釘住「到不了」：第二個中斷指定在該行時沒有注入（0:S 未注入）；若產品改動使它
    可達，這格變紅，必須重新評估是否仍屬已知限制五。"""
    if entry == "secured-return":
        key_k = _r18_l5_first_key(tmp_path, monkeypatch, "post")
    else:
        record = _r18_l5_record(tmp_path, monkeypatch, "all-pass")
        key_k = next(key for key in record.keys if key[0].endswith(".common_exit")
                     and _line_text(key[1]) == 'exit_done.add("repair")')
    line = _r18_l5_targets()["break-done"]
    scan, found, _seen, _second = _r18_l5_run_cell(tmp_path, monkeypatch, first_kind, key_k, ("run_ab", line))
    assert scan.phase != "before", "第一個中斷未被驅動 handler 接住"
    assert not scan.injected_s and found == ["0:S 未注入"], (scan.injected_s, found)
    assert line not in {key[1] for key in scan.window_keys if key[0] == "run_ab"}


def test_r18_l5_registry_matches_the_product_ast():
    """已知限制五的登錄表與產品 AST 核對：形狀完整、理由非空、豁免只列不變式 2 與 8、綁定延後處理 handler。"""
    handlers = _baseexception_handlers()
    assert _hscan_l5_shape_problems(_KNOWN_LIMIT_FIVE, handlers) == []
    assert set(_KNOWN_LIMIT_FIVE) <= set(_HSCAN_DEFERRED)
    assert all(spec["exempt"] == ("2", "8") for spec in _KNOWN_LIMIT_FIVE.values())
    spec = _KNOWN_LIMIT_FIVE[_R18_L5_DRIVER]
    assert _hscan_l5_shape_problems({_R18_L5_DRIVER: {**spec, "reason": " "}}, handlers)
    assert _hscan_l5_shape_problems({_R18_L5_DRIVER: {**spec, "exempt": ("2", "7")}}, handlers)
    assert _hscan_l5_shape_problems({_R18_L5_DRIVER: {**spec, "exempt": ()}}, handlers)
    assert _hscan_l5_shape_problems({("run_ab", "x", 1): spec}, handlers)
    other = next(item["locator"] for item in handlers if item["locator"] not in _HSCAN_DEFERRED)
    assert _hscan_l5_shape_problems({other: spec}, handlers)


def test_r18_l5_line_set_is_exactly_the_independent_ast_nodes():
    """登錄集合恰好是 {While 標頭行, 迴圈本體 Try 行} 加迴圈自己的 break 行：由另一種寫法的 AST 求得，與豁免函式
    實際採用的集合（_hscan_l5_applies 對迴圈每一行的判定）逐行相等。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    handler = _r18_l5_handler()
    independent = _r18_l5_independent_lines(source)
    assert _hscan_l5_lines(handler) == independent
    assert sorted(_line_text(line) for line in independent) == ["break", "break", "try:", "while True:"]
    _text, loop = _hscan_deferred_loop(handler)
    adopted = {line for line in range(loop.lineno, loop.end_lineno + 1)
               if _hscan_l5_applies(handler, ("run_ab", line, None))}
    assert adopted == independent


def test_r18_l5_exemption_applies_only_to_the_deferred_driver_double_injection_at_those_lines():
    """適用條件：單注入（沒有第二次注入的鍵）、其他 handler、其他函式、不在行集合的行一律不適用。"""
    handler = _r18_l5_handler()
    line = next(iter(_hscan_l5_lines(handler)))
    assert _hscan_l5_applies(handler, ("run_ab", line, None))
    assert _hscan_l5_applies(handler, ("run_ab", line))
    assert not _hscan_l5_applies(handler, None)
    assert not _hscan_l5_applies(handler, ("run_ab.<locals>.main_flow", line, None))
    inside = next(key for key in range(handler["try"][0], handler["try"][1]) if key not in _hscan_l5_lines(handler))
    assert not _hscan_l5_applies(handler, ("run_ab", inside, None))
    other = next(item for item in _baseexception_handlers() if item["locator"] != handler["locator"])
    assert not _hscan_l5_applies(other, ("run_ab", line, None))
    found = [_R18_L5_RAISED_2, _R18_L5_NO_REPORT_8]
    assert _hscan_l5_judge(other, ("run_ab", line, None), {"raised": 1}, found, 1, 2, Path("/nonexistent")) == (found, [])
    assert _hscan_l5_judge(handler, None, {"raised": 1}, found, 1, 2, Path("/nonexistent")) == (found, [])


def test_r18_l5_judge_filters_only_invariants_2_and_8_and_adds_positive_assertions(tmp_path):
    """弱化判定：只濾不變式 2、8；其餘（1、3、7、A09…）照留；正向斷言逐條可辨識。"""
    handler = _r18_l5_handler()
    key_s = ("run_ab", next(iter(_hscan_l5_lines(handler))), None)
    first, second = KeyboardInterrupt("first"), SystemExit(11)
    others = ["7:instance 沒有呼叫 cleanup", "A09:證據不足：實體輸出檢查未通過", "6:rename 前的中斷留下 PASS 報告"]
    found, exempted = _hscan_l5_judge(handler, key_s, {"raised": second},
                                      [_R18_L5_RAISED_2, *others, _R18_L5_NO_REPORT_8], first, second, tmp_path)
    assert found == others and exempted == [_R18_L5_RAISED_2, _R18_L5_NO_REPORT_8]
    assert _hscan_l5_judge(handler, key_s, {"raised": first}, [], first, second, tmp_path)[0] == [
        "L5:拋出的不是第二個注入物件"]
    assert _hscan_l5_judge(handler, key_s, {"result": object()}, [], first, second, tmp_path)[0] == [
        "L5:正常返回", "L5:拋出的不是第二個注入物件"]
    report = tmp_path / "ab-report.json"
    interrupt_event = {"kind": "exception_backfill", "exception_type": "SystemExit"}
    for payload, expected in (
        ({"verdict": "PASS", "events": [interrupt_event]}, ["L5:留下 PASS 報告"]),
        ({"verdict": "FAIL", "events": []}, ["L5:報告沒有中斷紀錄"]),
        ({"verdict": "FAIL", "events": [{"kind": "exception", "exception_type": "ValueError"}]},
         ["L5:報告沒有中斷紀錄"]),
        ({"verdict": "FAIL", "events": [interrupt_event]}, []),
        ({"verdict": "INFRA_ERROR", "events": [{"kind": "exception", "exception_type": "KeyboardInterrupt"}]}, []),
    ):
        report.write_text(json.dumps(payload), encoding="utf-8")
        assert _hscan_l5_judge(handler, key_s, {"raised": second}, [], first, second, tmp_path)[0] == expected, payload
    # 第一個中斷發生時報告已 rename（已知限制二）：早於兩個中斷的 PASS 報告放行，其餘斷言照舊。
    report.write_text(json.dumps({"verdict": "PASS", "events": []}), encoding="utf-8")
    assert _hscan_l5_judge(handler, key_s, {"raised": second}, [], first, second, tmp_path, renamed=True)[0] == []
    assert _hscan_l5_judge(handler, key_s, {"raised": first}, [], first, second, tmp_path, renamed=True)[0] == [
        "L5:拋出的不是第二個注入物件"]


def _r18_l5_mutated_source(edit):
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    mutated = edit(source)
    assert mutated != source
    return mutated


@pytest.mark.parametrize("name", ["statement-before-try", "statement-after-try", "second-try", "nested-loop-break",
                                  "statement-inside-try", "no-break", "else-clause", "second-handler"])
def test_r18_l5_new_statements_never_fall_silently_into_the_exemption(name):
    """修改過的原始碼：在迴圈本體 `try` 之前或之後多一個敘述、多一個 try、移除全部 break、加 else／第二個 handler，
    形狀核對必須報錯；把 break 放進巢狀迴圈、在 try 本體多一個敘述則形狀仍合法，但新增的行不在集合內
    （集合仍等於獨立求得的 {While 標頭、Try} 加迴圈自己的 break，且不含巢狀 break）。"""
    marker = "    while True:\n        try:\n            if caught:\n"
    handler_text = "        except BaseException as exc:  # noqa: BLE001 - 驅動迴圈"

    def edit(source):
        assert source.count(marker) == 1
        if name == "statement-before-try":
            return source.replace(marker, "    while True:\n        unguarded = 1\n        try:\n            if caught:\n")
        if name == "second-try":
            return source.replace(marker, "    while True:\n        try:\n            pass\n        except Exception:\n"
                                          "            pass\n        try:\n            if caught:\n")
        if name == "nested-loop-break":
            return source.replace(marker, "    while True:\n        try:\n            for _spare in ():\n"
                                          "                break\n            if caught:\n")
        if name == "statement-inside-try":
            return source.replace(marker, "    while True:\n        try:\n            inside = 1\n            if caught:\n")
        if name == "else-clause":
            return source.replace(marker, "    while True:\n        try:\n            if caught:\n").replace(
                "            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)\n",
                "            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)\n"
                "        else:\n            pass\n")
        if name == "second-handler":
            return source.replace(
                "            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)\n",
                "            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)\n"
                "        except Exception:\n            pass\n")
        if name == "no-break":
            return source.replace("                    break\n", "                    pass\n").replace(
                "            break\n        except BaseException as exc:  # noqa: BLE001 - 驅動迴圈",
                "            pass\n        except BaseException as exc:  # noqa: BLE001 - 驅動迴圈")
        assert name == "statement-after-try"
        tail = "            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)\n"
        assert source.count(tail) == 1
        return source.replace(tail, tail + "        trailing = 1\n")

    assert handler_text in Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    source = _r18_l5_mutated_source(edit)
    handlers = _baseexception_handlers(source)
    problems = _hscan_l5_shape_problems(_KNOWN_LIMIT_FIVE, handlers, source)
    handler = next((item for item in handlers if item["locator"] == _R18_L5_DRIVER), None)
    if name in {"nested-loop-break", "statement-inside-try"}:
        # 形狀仍合法：新增的行不得在集合內，集合與獨立求得的相同，且仍只有原來的 4 個節點。
        assert problems == [], problems
        lines = _hscan_l5_line_set(_hscan_deferred_loop(handler, source)[1])
        assert lines == _r18_l5_independent_lines(source)
        texts = source.splitlines()
        assert sorted(texts[line - 1].strip() for line in lines) == ["break", "break", "try:", "while True:"]
        extra = "inside = 1" if name == "statement-inside-try" else "for _spare in ():"
        extra_line = next(number for number, text in enumerate(texts, 1) if text.strip() == extra)
        assert extra_line not in lines
        assert not any(texts[line - 1].strip() == "break" and texts[line - 2].strip() == "for _spare in ():"
                       for line in lines)
    else:
        assert problems, name


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
def test_r18_l5_a09_refused_unsafe_out_dir_is_not_a_secured_claim(tmp_path, monkeypatch, first_kind):
    """A09 判定修正（第 18 輪，已知限制五／A09）：unsafe-out-dir 情境下，產品拒絕不安全目錄（條件算出 False、目錄被移除、重拋第一個
    中斷、沒有報告）。第一個中斷落在驅動迴圈延後處理的 `escaped = caught.pop()`（證明敘述早已執行），第二個中斷
    落在同一行再度到達時：證明敘述被執行不是「產品宣稱 SECURED」，不得要求實體輸出檢查（修前誤報 A09）。
    斷言重現原情境的事實：證明敘述已觀察、實體檢查未通過、SECURED 未成立；判定 0 違規。"""
    record = _r18_l5_record(tmp_path, monkeypatch, "unsafe-out-dir")
    key_k = next(key for key in record.keys if key[0] == "run_ab" and _line_text(key[1]) == "escaped = caught.pop()")
    scan, found, seen, _second = _r18_l5_run_cell(
        tmp_path, monkeypatch, first_kind, key_k, ("run_ab", key_k[1]), scenario="unsafe-out-dir")
    assert scan.injected_s
    assert found == [], found  # 修前：['A09:證據不足：實體輸出檢查未通過']
    # 修前的期望值：證明敘述在該鍵之前已執行（只看敘述，不看結果）；修後記錄階段以返回指令判定，期望為假。
    assert record.proof_at_key[key_k] is False and not record.secure_output_returned
    flags = seen["flags"]
    assert flags["proof_observed_at_injection"] is True, flags
    assert flags["physical_output_verified_at_injection"] is False, flags
    assert flags["secured_at_injection"] is False and flags["secure_proof_expected_at_injection"] is False, flags
    assert seen["report"] is None and not seen["returned"]
    assert type(seen["raised"]) is (KeyboardInterrupt if first_kind == "K" else SystemExit)
    assert not os.path.lexists(tmp_path / "out")


@_settrace_only
def test_r18_l5_a09_relaxation_does_not_make_secured_hold_for_a_secured_run(tmp_path, monkeypatch):
    """A09 放寬只讓「不要求證明」成立，不讓 SECURED 成立：全 PASS 情境（secure_output 回傳）的記錄仍要求證明；
    第一個 K 在 SECURED 之後、第二個中斷落在 `if not output_secured:`（產品若在此錯認未 SECURED 就會不寫報告）時，
    SECURED 仍由獨立觀察成立（flags），且必須有報告（不變式 8）。"""
    record = _r18_l5_record(tmp_path, monkeypatch, "all-pass")
    assert record.secure_output_returned
    after_proof = [key for key in record.keys if key[0].endswith(".secure_output")
                   and _line_text(key[1]) == "if not output_secured:"]
    assert after_proof and all(record.proof_at_key[key] is True for key in after_proof)
    key_k = _r18_l5_first_key(tmp_path, monkeypatch, "post")
    source, loop = _hscan_deferred_loop(_r18_l5_handler())
    line = next(node.lineno for node in ast.walk(loop) if isinstance(node, ast.If)
                and ast.get_source_segment(source, node.test) == "not output_secured")
    scan, found, seen, _second = _r18_l5_run_cell(tmp_path, monkeypatch, "K", key_k, ("run_ab", line))
    assert scan.injected_s
    assert seen["flags"]["secured_at_injection"] is True
    assert found == [], found
    assert seen["report"] is not None and seen["report"]["verdict"] != "PASS"


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
@pytest.mark.parametrize("second_where", ["while", "try"])
def test_r18_l5_pass_report_written_before_both_interrupts_is_known_limit_two_not_five(
    tmp_path, monkeypatch, second_where, first_kind,
):
    """與已知限制二重疊的格：第一個中斷落在共同出口報告迴圈、報告已 rename 之後的 `break`（已知限制二），驅動 handler
    登記後，第二個中斷落在回邊或 try 標頭而逸出：磁碟上的 PASS 報告早於兩個中斷，豁免只放行這個前提
    （renamed_at_injection），仍要求拋出第二個物件、不正常返回，且不變式 6 以外的檢查照舊。"""
    record = _r18_l5_record(tmp_path, monkeypatch, "all-pass")
    key_k = next(key for key in record.keys if key[0].endswith(".common_exit") and _line_text(key[1]) == "break")
    line = _r18_l5_targets()[second_where]
    scan, found, seen, second = _r18_l5_run_cell(tmp_path, monkeypatch, first_kind, key_k, ("run_ab", line))
    assert scan.injected_s and found == [], found
    assert seen["raised"] is second and not seen["returned"]
    assert seen["flags"]["renamed_at_injection"] is True
    assert seen["report"] is not None and seen["report"]["verdict"] == "PASS"
    assert _R18_L5_RAISED_2 in scan.l5_exempted


# ==== 第 19 輪 R19-01（編排者裁決，依 OD-112）：重入路徑上不重複提交事件 ========================================


class _R19Seq(_SeqScan):
    """R19-01：依序注入多個中斷（與 _SeqScan 相同的步驟格式），並讓判斷器取得第一次注入的事實。
    任何一次 `_record_interrupt` 之後，把追蹤裝回堆疊上所有 ab_runner 的 frame（guard 接住中斷時，
    共同出口與驅動迴圈的 frame 都還在堆疊上，之後落在它們身上的行才會被下一個步驟選中）。"""

    def _local(self, frame, event, _arg):
        if event != "line" or self.next_step >= len(self.steps):
            return self._local
        suffix, text, exception = self.steps[self.next_step]
        if frame.f_code.co_qualname.endswith(suffix) and _line_text(frame.f_lineno) == text:
            self.next_step += 1
            self.fired.append((frame.f_code.co_qualname, frame.f_lineno))
            self.injected = True
            self.injection_frame = frame
            if self.on_inject is not None:
                self.on_inject()
            raise exception
        return self._local

    def record_hook(self, original):
        def record(state, exc, point, *args, **kwargs):
            caller = sys._getframe(1)
            result = original(state, exc, point, *args, **kwargs)
            if self.next_step < len(self.steps):
                sys.settrace(self._global)
                frame = caller
                while frame is not None:
                    if frame.f_code.co_filename == _AB_RUNNER_CODE_FILE:
                        frame.f_trace = self._local
                    frame = frame.f_back
            return result

        return record


def _r19_run_sequence(tmp_path, monkeypatch, scenario, steps):
    """依序注入 steps（(qualname 結尾, 行原文, 例外)）；回傳 (scan, outcome, 報告或 None, 判斷器違反)。"""
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path, patch, scenario)
        scan = _R19Seq(steps, output_dir=tmp_path / "out")
        scan.on_inject = lambda: _scan_capture_injection_facts(flags, scan, captured)
        patch.setattr(ab_runner, "_record_interrupt", scan.record_hook(ab_runner._record_interrupt))
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 檢查出口物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        flags["monitor_heartbeat_ok"] = scan.monitor_heartbeat_ok
        flags["created_output_identity"] = scan.created_output_identity = flags.get("created_output_identity")
        flags["output_dir"] = scan.output_dir
        _scan_finalize_security_samples(flags, scan)
        flags["secured_observed"] = flags.get("secured_observed", flags.get("secured_at_injection", False))
        path = tmp_path / "out" / "ab-report.json"
        report = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
        found = _scan_violations(outcome, steps[0][2], flags, calls, captured, tmp_path / "out")
        return scan, outcome, report, found


def _r19_count(report, point, kind):
    return sum(1 for event in report["events"] if event["point"] == point and event["kind"] == kind)


_R19_RECORDED = (".record_inventory", "inventory_recorded = True")
_R19_SAVE_LINES = ("inventory_interrupt = record_guard_result", 'exit_done.add("inventory_record")')
_R19_INVENTORY_LINE = (".inventory", "required = _required_output_paths(manifest, state.side_results(), output)")
_R19_CALL_LINE = (".call_inventory", "ok, value, event = _call_dependency(")


@_settrace_only
@pytest.mark.parametrize("save_line", _R19_SAVE_LINES)
@pytest.mark.parametrize("first_kind", ["K", "S"])
def test_r19_01_inventory_value_event_is_committed_once_when_the_record_is_redone(
    tmp_path, monkeypatch, first_kind, save_line,
):
    """R19-01：列冊入冊的第一個中斷落在 `inventory_recorded = True`（value 事件已提交、旗標未設），由 guard 接住並
    返回；第二個中斷落在 guard 返回後、完成標記之前（保存返回值的行或 `exit_done.add`），逸出共同出口。重新進入時
    `record_inventory` 重做，value 事件以 journal 判斷已提交、不再發：判斷器（A-17 恰好一筆）無違反，
    報告恰好一筆 run.output_inventory value 事件。K 先到、S 先到各一。敏感度：變異 r19-01-inventory-redo-emits-again。"""
    first = KeyboardInterrupt("r19-01 first") if first_kind == "K" else SystemExit(5)
    second = SystemExit(7) if first_kind == "K" else KeyboardInterrupt("r19-01 second")
    steps = [(*_R19_RECORDED, first), (".common_exit", save_line, second)]
    scan, outcome, report, found = _r19_run_sequence(tmp_path, monkeypatch, "saved-return-violation", steps)
    assert scan.next_step == 2, scan.fired
    assert outcome.get("raised") is first
    assert report is not None
    assert _r19_count(report, "run.output_inventory", "value") == 1, report["events"]
    assert found == [], found


@_settrace_only
@pytest.mark.parametrize("save_line", _R19_SAVE_LINES)
def test_r19_01_control_all_pass_same_sequence_has_no_inventory_violation(tmp_path, monkeypatch, save_line):
    """R19-01 對照：列冊沒有違規（all-pass）時走同一個兩次中斷序列，不發 value 事件，判斷器無違反。"""
    steps = [(*_R19_RECORDED, KeyboardInterrupt("r19-01 control")), (".common_exit", save_line, SystemExit(7))]
    scan, outcome, report, found = _r19_run_sequence(tmp_path, monkeypatch, "all-pass", steps)
    assert scan.next_step == 2, scan.fired
    assert report is not None
    assert _r19_count(report, "run.output_inventory", "value") == 0
    assert found == [], found


@_settrace_only
@pytest.mark.parametrize("branch", ["exception", "not-attempted"])
def test_r19_01_inventory_incomplete_derived_event_from_the_record_is_committed_once(tmp_path, monkeypatch, branch):
    """R19-01 原則性稽核：`record_inventory` 另外兩處 derived 事件（列冊依賴以非一般例外結束；列冊根本沒完成）
    也以 journal 判斷，重做時不重發。兩次列冊嘗試都被 K 打斷（exception：K 落在列冊函式內，由依賴包裝接住；
    not-attempted：第二次嘗試的依賴呼叫行前被打斷），第三個 K 落在 `inventory_recorded = True`（derived 已提交），
    第四個落在保存行而逸出：報告恰好一筆 run.output_inventory_incomplete derived。
    屬收斂條件 8 之外的多次中斷，只驗證不重發。敏感度：變異 r19-01-inventory-derived-exception-redo、
    r19-01-inventory-not-attempted-redo。"""
    second_attempt = _R19_INVENTORY_LINE if branch == "exception" else _R19_CALL_LINE
    steps = [(*_R19_INVENTORY_LINE, KeyboardInterrupt("r19-01 inventory 1")),
             (*second_attempt, KeyboardInterrupt("r19-01 inventory 2")),
             (*_R19_RECORDED, KeyboardInterrupt("r19-01 recorded")),
             (".common_exit", "inventory_interrupt = record_guard_result", SystemExit(7))]
    scan, outcome, report, _found = _r19_run_sequence(tmp_path, monkeypatch, "all-pass", steps)
    assert scan.next_step == 4, scan.fired
    assert report is not None
    assert _r19_count(report, "run.output_inventory_incomplete", "derived") == 1, report["events"]


@_settrace_only
def test_r19_01_inventory_incomplete_record_derived_event_is_committed_once(tmp_path, monkeypatch):
    """R19-01 原則性稽核：`record_inventory_incomplete` 的 derived 事件。第一個中斷打斷 `record_inventory`
    （guard 返回非 None），第二個中斷落在 `record_inventory_incomplete` 的 derived 事件之後、guard 接住並返回，
    第三個落在 `exit_done.add("inventory_incomplete")` 而逸出；重新進入時這一段重做，derived 以 journal
    （point、kind、attempt、cause_seq）判斷已提交，不重發。屬收斂條件 8 之外的三次中斷。
    敏感度：變異 r19-01-inventory-incomplete-derived-redo。"""
    steps = [(*_R19_RECORDED, KeyboardInterrupt("r19-01 first")),
             (".record_inventory_incomplete", 'state.notes.append("output file inventory incomplete")',
              SystemExit(8)),
             (".common_exit", 'exit_done.add("inventory_incomplete")', KeyboardInterrupt("r19-01 third"))]
    scan, outcome, report, _found = _r19_run_sequence(tmp_path, monkeypatch, "saved-return-violation", steps)
    assert scan.next_step == 3, scan.fired
    assert report is not None
    assert _r19_count(report, "run.output_inventory_incomplete", "derived") == 1, report["events"]
    assert _r19_count(report, "run.output_inventory", "value") == 1, report["events"]


def test_r19_01_caller_window_registry_matches_the_product_ast():
    """R19-01：呼叫端延續視窗登錄表以 AST 核對（返回型 handler 都已登錄、停止形狀在產品中存在且唯一），並附反向樣本：
    未登錄、缺理由、缺停止形狀、停止呼叫不存在、停止呼叫不唯一、停止呼叫沒有呼叫點、新增未登錄的返回型 handler 都回報。
    稽核表每個返回型 handler 至少一個呼叫點。敏感度：變異 r19-01-caller-window-off（掃描格）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    handlers = _baseexception_handlers()
    assert _hscan_caller_window_problems(_HSCAN_CALLER_WINDOW, handlers) == []
    assert set(_hscan_returning_handlers(handlers)) == set(_HSCAN_CALLER_WINDOW)
    audit = _hscan_caller_audit(handlers)
    assert set(audit) == set(_HSCAN_CALLER_WINDOW) and all(audit.values()), audit
    guard_locator = next(locator for locator in _HSCAN_CALLER_WINDOW if locator[0].endswith(".guard"))
    spec = _HSCAN_CALLER_WINDOW[guard_locator]
    assert any("未登錄" in item for item in _hscan_caller_window_problems({}, handlers))
    assert any("缺少理由" in item for item in _hscan_caller_window_problems(
        {**_HSCAN_CALLER_WINDOW, guard_locator: {**spec, "reason": " "}}, handlers))
    assert any("缺少停止點形狀" in item for item in _hscan_caller_window_problems(
        {**_HSCAN_CALLER_WINDOW, guard_locator: {**spec, "stop_calls": (), "exit_done": False}}, handlers))
    assert any("定義 0 次" in item for item in _hscan_caller_window_problems(
        {**_HSCAN_CALLER_WINDOW, guard_locator: {**spec, "stop_calls": ("no_such_function",)}}, handlers))
    duplicated = source + "\n\ndef guard():\n    pass\n"
    assert any("定義 2 次" in item for item in _hscan_caller_window_problems(
        _HSCAN_CALLER_WINDOW, _baseexception_handlers(duplicated), duplicated))
    lonely = source + "\n\ndef lonely():\n    pass\n"
    assert any("沒有呼叫點" in item for item in _hscan_caller_window_problems(
        {**_HSCAN_CALLER_WINDOW, guard_locator: {**spec, "stop_calls": ("lonely",)}},
        _baseexception_handlers(lonely), lonely))
    returning = source + (
        "\n\ndef another_swallower(state):\n    try:\n        state.run()\n"
        "    except BaseException as exc:\n        _record_interrupt(state, exc, \"x.y\")\n        return None\n")
    assert any("返回型 handler 卻未登錄" in item for item in _hscan_caller_window_problems(
        _HSCAN_CALLER_WINDOW, _baseexception_handlers(returning), returning))


def test_r19_01_caller_stop_lines_come_from_the_ast_shape():
    """R19-01：guard 的停止行是呼叫端（共同出口）的 `exit_done.add(...)` 與每一個 guard 呼叫敘述；
    保存返回值的行（`inventory_interrupt = record_guard_result`）不是停止行，它在視窗內。"""
    tree = ast.parse(Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8"))
    common_exit = next(node for node in _hscan_function_nodes(tree) if node.name == "common_exit")
    guard_locator = next(locator for locator in _HSCAN_CALLER_WINDOW if locator[0].endswith(".guard"))
    stops = _hscan_stop_statement_lines(common_exit, _HSCAN_CALLER_WINDOW[guard_locator])
    texts = [_line_text(line) for line in sorted(stops)]
    assert 'exit_done.add("inventory_record")' in texts
    assert 'record_guard_result = guard("run.common_exit", record_inventory)' in texts
    assert "inventory_interrupt = record_guard_result" not in texts
    assert all(text.startswith(("exit_done.add(", "guard(", "call_guard_result = guard(", "record_guard_result = guard("))
               or "guard(" in text for text in texts), texts


def _r19_window_cells(tmp_path, monkeypatch, handler_filter, scenario, first_key, wanted_texts, first="K"):
    """記錄 handler 的視窗（K 在 first_key 注入），回傳 (視窗鍵, 在 wanted 呼叫端函式的視窗鍵, handler, 記錄)。"""
    record = _scan_record(tmp_path / "rec", monkeypatch, scenario)
    handler = next(item for item in _baseexception_handlers() if handler_filter(item))
    key_k = next(key for key in record.keys if first_key(key))
    cell = tmp_path / "window"
    cell.mkdir()
    scan, _found = _hscan_run(cell, monkeypatch, scenario, handler, key_k, record=record, first=first)
    return scan, handler, key_k, record


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
def test_r19_01_guard_window_continues_in_the_caller_until_the_completion_marker(tmp_path, monkeypatch, first_kind):
    """R19-01 代表格（審查者重現的情境）：guard 接住 `record_inventory` 的 `inventory_recorded = True` 上的第一個中斷
    後返回，視窗延續到共同出口：含保存返回值的 `inventory_interrupt = record_guard_result`，並以 `exit_done.add(...)`
    為停止行（計入）；在這兩行注入第二個中斷，判斷器無違反（修正後不重發 value 事件）。K、S 先到各一。
    敏感度：變異 r19-01-caller-window-off（視窗沒有這兩行）、r19-01-inventory-redo-emits-again（判斷器回 10:）。"""
    scenario = "saved-return-violation"
    scan, handler, key_k, record = _r19_window_cells(
        tmp_path, monkeypatch, lambda item: item["qualname"].endswith(".guard") and item["text"].startswith("_record_interrupt"),
        scenario, lambda key: key[0].endswith(".record_inventory") and _line_text(key[1]) == "inventory_recorded = True",
        None, first=first_kind)
    assert scan.phase == "after", scan.phase
    caller_keys = [key for key in scan.window_keys if key[0].endswith(".common_exit")]
    texts = [_line_text(key[1]) for key in caller_keys]
    assert "inventory_interrupt = record_guard_result" in texts, texts
    assert 'exit_done.add("inventory_record")' in texts, texts
    # 停止行是 `exit_done.add`，視窗到此為止：之後的 `if "inventory_record" not in exit_done and inventory_recorded:` 不在視窗。
    assert texts[-1] == 'exit_done.add("inventory_record")', texts
    for number, text in enumerate(("inventory_interrupt = record_guard_result", 'exit_done.add("inventory_record")')):
        key_s = next(key for key in caller_keys if _line_text(key[1]) == text)
        cell = tmp_path / f"cell{number}"
        cell.mkdir()
        run_scan, found = _hscan_run(cell, monkeypatch, scenario, handler, key_k, key_s=key_s, record=record,
                                     first=first_kind)
        assert run_scan.injected_s, text
        assert found == [], (text, found)


@_settrace_only
def test_r19_01_call_dependency_window_continues_in_the_caller(tmp_path, monkeypatch):
    """R19-01：依賴包裝 `_call_dependency` 接住列冊函式內的第一個 K 後返回呼叫端 `call_inventory`；視窗延續到呼叫端
    （解包後的判斷與保存旗標的行），到下一個受保護呼叫或 frame 返回為止；在這些行注入第二個中斷都不違反。"""
    scenario = "saved-return-violation"
    scan, handler, key_k, record = _r19_window_cells(
        tmp_path, monkeypatch,
        lambda item: item["qualname"] == "_call_dependency" and item["text"].startswith("_record_interrupt"),
        scenario,
        lambda key: key[0].endswith(".inventory") and _line_text(key[1]).startswith("required = _required_output_paths"),
        None)
    caller_keys = [key for key in scan.window_keys if key[0].endswith(".call_inventory")]
    assert caller_keys, scan.window_keys
    for number, key_s in enumerate(caller_keys):
        cell = tmp_path / f"cell{number}"
        cell.mkdir()
        run_scan, found = _hscan_run(cell, monkeypatch, scenario, handler, key_k, key_s=key_s, record=record)
        assert run_scan.injected_s, key_s
        assert found == [], (key_s, _line_text(key_s[1]), found)


@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
def test_r19_01_redo_interrupted_before_its_entry_requires_the_derived_result(tmp_path, monkeypatch, first_kind):
    """s3.md 第 15 輪第 3 項（協調者裁定 (b)）：第一個中斷（K 或 S）打斷列冊依賴的第一次呼叫，第二個 K 落在補做
    （attempt=2）進入之前（呼叫端 `call_inventory` 的依賴呼叫行，停止行計入視窗）：補做被中斷，判斷器不回
    `9:未補做`，改要求衍生結果成立（`run.output_inventory_incomplete` derived）。條件以實際事實判定
    （第二次注入時依賴呼叫紀錄沒有 attempt=2）。敏感度：變異 r19-03-redo-interrupt-no-derived-event。"""
    first = KeyboardInterrupt("r19 redo first") if first_kind == "K" else SystemExit(5)
    steps = [(*_R19_INVENTORY_LINE, first), (*_R19_CALL_LINE, KeyboardInterrupt("r19 redo second"))]
    scan, outcome, report, found = _r19_run_sequence(tmp_path, monkeypatch, "all-pass", steps)
    assert scan.next_step == 2, scan.fired
    assert outcome.get("raised") is first
    assert report is not None
    assert _r19_count(report, "run.output_inventory_incomplete", "derived") == 1, report["events"]
    assert not any(event["point"] == "run.output_inventory" and event["attempt"] == 2 for event in report["events"])
    assert found == [], found


def test_r19_01_missing_redo_judgement_depends_on_facts_not_position():
    """補做事件缺失時的判定單元測試：事實顯示補做在進入前被第二個中斷打斷（僅限登錄的三個點）才改驗衍生結果；
    衍生結果缺失回報 `9:補做被中斷但衍生結果缺失`；沒有這個事實一律是 `9:未補做`。"""
    inventory = ("run.output_inventory", None, None, 2)
    derived = [{"point": "run.output_inventory_incomplete", "kind": "derived"}]
    assert _scan_missing_redo_violations(inventory, [inventory], derived, None) == []
    assert _scan_missing_redo_violations(inventory, [inventory], [], None) == [
        "9:補做被中斷但衍生結果缺失 run.output_inventory attempt=2"]
    assert _scan_missing_redo_violations(inventory, [], derived, None) == ["9:未補做 run.output_inventory attempt=2"]
    primary = ("run.finished_at", None, None, 2)
    assert _scan_missing_redo_violations(primary, [primary], [{"point": "run.finished_at_fallback"}], None) == []
    assert _scan_missing_redo_violations(primary, [primary], [], None)
    fallback = ("run.finished_at_fallback", None, None, 2)
    assert _scan_missing_redo_violations(fallback, [fallback], [], {"finished_at": "t", "started_at": "t"}) == []
    assert _scan_missing_redo_violations(fallback, [fallback], [], {"finished_at": "u", "started_at": "t"})
    cleanup = ("side.cleanup", 1, "A", 2)
    assert _scan_missing_redo_violations(cleanup, [cleanup], derived, None) == ["9:未補做 side.cleanup attempt=2"]


# ==== 第 20 輪：有上限的重做迴圈（進入前中斷不消耗外部呼叫）、run notes 去重、I9 補做放寬收緊 ===========================
#
# 迴圈稽核（`ab_runner.py`）：每個有次數上限的重試或重做迴圈各一列，寫明受保護的「外部」與上限的依據。
# 表中「進入前」指中斷落在外部尚未被呼叫的位置，「進入後」指落在外部被呼叫者（或其下層）的 frame 內；
# 兩者總和不超過故障模型的 2（收斂條件第 8 點）。本輪納入逐列測試的是 stage_cleanup 與 finish_owned 段落迴圈。
_R20_LOOP_AUDIT = {
    "stage_cleanup 包裝嘗試": (
        "納入", "外部：dut_state.cleanup_instance（Python 函式，吞掉一般例外）",
        "包裝嘗試上限＝1＋故障模型中斷數（3），實際外部呼叫上限 2（第 14 輪第 4 項）；進入前被打斷的嘗試不消耗外部呼叫"),
    "finish_owned 段落迴圈": (
        "納入", "外部：各段自己的受保護呼叫（match_paths、snapshot、verify、cleanup、tree）與入冊",
        "每段最多 1＋故障模型中斷數（3）次；模型外（三個以上中斷）才會放棄該段，已知限制"),
    "call_inventory 嘗試": (
        "排除", "外部：列冊依賴（唯讀走訪輸出目錄，無外部副作用）",
        "上限 2 由第 15 輪第 3 項裁決：補做被中斷時改記衍生結果（run.output_inventory_incomplete），不要求第三次"),
    "record_finished_at 主來源與 fallback": (
        "排除", "外部：時鐘（無副作用）",
        "上限 2 由第 15 輪第 3 項裁決：補做被中斷時降級到 fallback／開始時間，衍生結果成立"),
    "guard retry_if": (
        "排除", "外部：被保護的入冊或判斷呼叫",
        "retry_if 只重試一次，且重試對象是 T6 自己的入冊（無外部副作用）；進入前中斷由共同出口重入涵蓋"),
    "共同出口重新進入": (
        "排除", "外部：無（T6 自有收尾）", "第三次逸出後 phase 設為 done 直接重拋第一個中斷（既有裁決），不涉外部呼叫"),
    "報告嘗試迴圈": (
        "排除", "外部：報告寫入", "最多兩次嘗試（設計 §3.8）；兩次都失敗是 I3 的明文例外"),
    "_collect_findings 兩次嘗試": (
        "排除", "外部：單側只讀收集（無副作用）", "設計 §3.3：最多兩次；失敗只記診斷，不影響外部收尾"),
    "驅動迴圈": (
        "排除", "外部：無", "每個逸出例外各處理一次（caught.pop），不是以次數為上限的重做"),
}

def _r20_dut_state_file():
    from tools.stage3 import dut_state
    return dut_state._cleanup_run_dir.__code__.co_filename


class _R20Seq(_R19Seq):
    """第 20 輪：依序注入，並能把中斷放在 dut_state（真正的外部 cleanup 被呼叫者）的 frame 內；
    同時以 qualname 計算 ab_runner 函式被呼叫的次數（判斷段落重做、放棄函式有沒有被執行）。"""

    def __init__(self, steps, *, output_dir=None):
        super().__init__(steps, output_dir=output_dir)
        self.dut_file = _r20_dut_state_file()
        self.calls = {}

    def _global(self, frame, event, arg):
        if event == "call":
            if frame.f_code.co_filename == self.dut_file:
                return self._local
            if frame.f_code.co_filename == _AB_RUNNER_CODE_FILE:
                name = frame.f_code.co_qualname
                self.calls[name] = self.calls.get(name, 0) + 1
        return super()._global(frame, event, arg)

    def _local(self, frame, event, _arg):
        if event != "line" or self.next_step >= len(self.steps):
            return self._local
        suffix, text, exception = self.steps[self.next_step]
        line = linecache.getline(frame.f_code.co_filename, frame.f_lineno).strip()
        if frame.f_code.co_qualname.endswith(suffix) and line == text:
            self.next_step += 1
            self.fired.append((frame.f_code.co_qualname, frame.f_lineno))
            self.injected = True
            self.injection_frame = frame
            if self.on_inject is not None:
                self.on_inject()
            raise exception
        return self._local


    def record_hook(self, original):
        """與 _R19Seq 相同，但步驟用完之後仍重新安裝追蹤，才能數到最後一次注入之後的函式呼叫。"""
        def record(state, exc, point, *args, **kwargs):
            caller = sys._getframe(1)
            result = original(state, exc, point, *args, **kwargs)
            sys.settrace(self._global)
            frame = caller
            while frame is not None:
                if frame.f_code.co_filename == _AB_RUNNER_CODE_FILE:
                    frame.f_trace = self._local
                frame = frame.f_back
            return result

        return record


def _r20_run(tmp_path, monkeypatch, steps, *, scenario="all-pass", setup=None):
    """依序注入 steps（(qualname 結尾, 行原文, 例外)）；回傳 SimpleNamespace(scan, outcome, report, found, flags, events)。
    steps 為空時不注入（對照格），found 為 None。"""
    with monkeypatch.context() as patch:
        env, flags, calls, captured = _scan_prepare(tmp_path, patch, scenario)
        if setup is not None:
            setup(patch, tmp_path)
        scan = _R20Seq(steps, output_dir=tmp_path / "out")
        scan.on_inject = lambda: _scan_capture_injection_facts(flags, scan, captured)
        patch.setattr(ab_runner, "_record_interrupt", scan.record_hook(ab_runner._record_interrupt))
        outcome = {}
        try:
            outcome["result"] = scan.run(lambda: _run(tmp_path, env))
        except pytest.skip.Exception:
            raise
        except BaseException as exc:  # noqa: BLE001 - 檢查出口物件
            outcome["raised"] = exc
        _scan_remove_leaked_run_dirs(flags["instances"])
        flags["monitor_heartbeat_ok"] = scan.monitor_heartbeat_ok
        flags["created_output_identity"] = scan.created_output_identity = flags.get("created_output_identity")
        flags["output_dir"] = scan.output_dir
        _scan_finalize_security_samples(flags, scan)
        flags["secured_observed"] = flags.get("secured_observed", flags.get("secured_at_injection", False))
        path = tmp_path / "out" / "ab-report.json"
        report = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
        found = _scan_violations(outcome, steps[0][2], flags, calls, captured, tmp_path / "out") if steps else None
        events = list(captured["state"].journal.events) if "state" in captured else []
        return SimpleNamespace(scan=scan, outcome=outcome, report=report, found=found, flags=flags, events=events)


# cleanup 的位置（進入前：外部尚未被呼叫；進入後：落在 dut_state 的 frame 內）。
_R20_PRE_ENTERED = (".cleanup_instance", "progress.cleanup_entered = True")
_R20_PRE_CALL = (".cleanup_instance",
                 "progress.cleanup_returned = [_text(item) for item in dut_state.cleanup_instance(instance)]")
_R20_PRE_STAGE_CALL = (".stage_cleanup", "cleanup_ok, cleanup_value = dependency(")
_R20_PRE_DEP_WRAPPER = (".dependency", "ok, value, event = _call_dependency(")
_R20_PRE_CD_TRY = ("_call_dependency", "call_kwargs: dict[str, Any] = dict(kwargs or {})")
_R20_POST_FIRST = ("cleanup_instance", 'if os.name == "nt":')
_R20_POST_DEEP = ("_cleanup_run_dir", "record = root / _RUN_DIR_RECORD")


def _r20_cleanup_calls(cell):
    """第一輪 A 側 instance 的外部 cleanup 實際呼叫次數（測試替身在呼叫時記錄，不看產品旗標）。"""
    return cell.flags["cleaned"].count(id(cell.flags["instances"][0]))


def _r20_assert_cleanup_cell(cell, calls, first):
    assert cell.found == [], cell.found
    assert cell.scan.next_step == len(cell.scan.steps), cell.scan.fired
    assert cell.outcome.get("raised") is first
    assert all(id(item) in cell.flags["cleaned"] for item in cell.flags["instances"])
    assert _r20_cleanup_calls(cell) == calls, (_r20_cleanup_calls(cell), cell.scan.fired)
    assert cell.report is not None and cell.report["verdict"] in {"INFRA_ERROR", "ABORTED"}


def _r20_pair(order):
    return ((KeyboardInterrupt("r20 first"), SystemExit(7)) if order == "KS"
            else (SystemExit(5), KeyboardInterrupt("r20 second")))


def test_r20_loop_audit_table_and_limit_constants():
    """迴圈稽核表的結構、以及兩個重做迴圈共用同一個具名常數推導上限。"""
    assert all(len(row) == 3 and row[0] in {"納入", "排除"} and all(row) for row in _R20_LOOP_AUDIT.values())
    assert ab_runner._MODEL_MAX_INTERRUPTS == 2
    assert ab_runner._REDO_ATTEMPT_LIMIT == ab_runner._MODEL_MAX_INTERRUPTS + 1 == _SCAN_CLEANUP_ATTEMPT_LIMIT
    assert ab_runner._CLEANUP_CALL_LIMIT == _SCAN_CLEANUP_CALL_LIMIT == 2
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    uses = [node for node in ast.walk(ast.parse(source))
            if isinstance(node, ast.Name) and node.id == "_REDO_ATTEMPT_LIMIT" and isinstance(node.ctx, ast.Load)]
    assert len(uses) >= 2, "stage_cleanup 與 finish_owned 段落迴圈都要以同一個常數推導上限"


# 列 (0, 0)：沒有中斷。
@_settrace_only
def test_r20_cleanup_row_0_0_no_interrupt_calls_the_external_once(tmp_path, monkeypatch):
    cell = _r20_run(tmp_path, monkeypatch, [])
    assert _r20_cleanup_calls(cell) == 1
    assert all(id(item) in cell.flags["cleaned"] for item in cell.flags["instances"])
    assert [event["attempt"] for event in cell.events
            if event["point"] == "side.cleanup" and event["round"] == 1 and event["side"] == "A"] == [1]


# 列 (1, 0)：一個進入前的中斷，補做一次，外部恰好呼叫 1 次。
@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
@pytest.mark.parametrize("where", ["entered", "call", "stage-call"])
def test_r20_cleanup_row_1_0_one_pre_entry_interrupt_calls_the_external_once(
    tmp_path, monkeypatch, where, first_kind,
):
    first = KeyboardInterrupt("r20") if first_kind == "K" else SystemExit(5)
    position = {"entered": _R20_PRE_ENTERED, "call": _R20_PRE_CALL, "stage-call": _R20_PRE_STAGE_CALL}[where]
    cell = _r20_run(tmp_path, monkeypatch, [(*position, first)])
    _r20_assert_cleanup_cell(cell, 1, first)


# 列 (2, 0)：兩個都在進入前（審查者的 12 格）：外部恰好呼叫 1 次、instance 已清理。
@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("second", ["stage-call", "dep-wrapper", "call-dependency-try"])
@pytest.mark.parametrize("first", ["entered", "call"])
def test_r20_cleanup_row_2_0_two_pre_entry_interrupts_still_call_the_external_once(
    tmp_path, monkeypatch, first, second, order,
):
    """R20-01：兩個中斷都在外部 cleanup 進入前；修前嘗試次數用完而 cleanup_instance 呼叫 0 次、instance 遺留。
    修後第三次包裝嘗試呼叫外部一次。"""
    a, b = _r20_pair(order)
    steps = [(*{"entered": _R20_PRE_ENTERED, "call": _R20_PRE_CALL}[first], a),
             (*{"stage-call": _R20_PRE_STAGE_CALL, "dep-wrapper": _R20_PRE_DEP_WRAPPER,
                "call-dependency-try": _R20_PRE_CD_TRY}[second], b)]
    cell = _r20_run(tmp_path, monkeypatch, steps)
    _r20_assert_cleanup_cell(cell, 1, a)


# 列 (2, 0) 的補充：兩個都在包裝自己的第一行（兩次都由 _call_dependency 接住）、兩個都在補做呼叫行（兩次都逸出）。
@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("position", ["entered", "stage-call"])
def test_r20_cleanup_row_2_0_same_position_twice(tmp_path, monkeypatch, position, order):
    a, b = _r20_pair(order)
    place = {"entered": _R20_PRE_ENTERED, "stage-call": _R20_PRE_STAGE_CALL}[position]
    cell = _r20_run(tmp_path, monkeypatch, [(*place, a), (*place, b)])
    _r20_assert_cleanup_cell(cell, 1, a)


# 列 (0, 1)：一個進入後（真正的 dut_state.cleanup_instance 第一行、下層 _cleanup_run_dir）：補償呼叫，共 2 次。
@_settrace_only
@pytest.mark.parametrize("first_kind", ["K", "S"])
@pytest.mark.parametrize("where", ["dut-first-line", "dut-deep"])
def test_r20_cleanup_row_0_1_one_post_entry_interrupt_in_the_real_callee(tmp_path, monkeypatch, where, first_kind):
    """D1／D2：中斷落在真正的 dut_state.cleanup_instance（或其下層）內，traceback 越過區域包裝的 frame，
    判定為已進入；第二次呼叫只補償呼叫中被中斷，共 2 次。"""
    first = KeyboardInterrupt("r20") if first_kind == "K" else SystemExit(5)
    position = {"dut-first-line": _R20_POST_FIRST, "dut-deep": _R20_POST_DEEP}[where]
    cell = _r20_run(tmp_path, monkeypatch, [(*position, first)])
    _r20_assert_cleanup_cell(cell, 2, first)
    exceptions = [row for row in cell.events if row["point"] == "side.cleanup" and row["kind"] == "exception"
                  and row["round"] == 1 and row["side"] == "A"]
    assert len(exceptions) == 1
    # 真正被呼叫者的 frame 在 traceback 中（判定為已進入）；測試用的替身包裝是模組屬性，它的 frame 同樣在鏈上。
    assert any(frame.f_code.co_filename == _r20_dut_state_file()
               for frame in _r20_traceback_frames(exceptions[0]["_exception"]))


def _r20_traceback_frames(exc):
    tb = exc.__traceback__
    while tb is not None:
        yield tb.tb_frame
        tb = tb.tb_next


# 列 (1, 1)：一個進入前、一個進入後（兩種順序）：外部實際呼叫 2 次，不做第三次。
@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("shape", ["pre-then-post", "post-then-pre"])
def test_r20_cleanup_row_1_1_one_pre_and_one_post_call_the_external_twice(tmp_path, monkeypatch, shape, order):
    a, b = _r20_pair(order)
    steps = ([(*_R20_PRE_ENTERED, a), (*_R20_POST_FIRST, b)] if shape == "pre-then-post"
             else [(*_R20_POST_FIRST, a), (*_R20_PRE_STAGE_CALL, b)])
    cell = _r20_run(tmp_path, monkeypatch, steps)
    _r20_assert_cleanup_cell(cell, 2, a)


# 列 (0, 2)：兩個都在進入後：外部呼叫 2 次，不做第三次（第 14 輪第 4 項上限）；instance 可能未清乾淨，由衍生事件記下。
@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("second", ["dut-first-line", "dut-deep"])
def test_r20_cleanup_row_0_2_two_post_entry_interrupts_do_not_call_a_third_time(tmp_path, monkeypatch, second, order):
    a, b = _r20_pair(order)
    steps = [(*_R20_POST_FIRST, a), (*{"dut-first-line": _R20_POST_FIRST, "dut-deep": _R20_POST_DEEP}[second], b)]
    cell = _r20_run(tmp_path, monkeypatch, steps)
    _r20_assert_cleanup_cell(cell, 2, a)
    derived = [row for row in cell.events if row["point"] == "side.cleanup_result" and row["kind"] == "derived"
               and row["round"] == 1 and row["side"] == "A"]
    assert len(derived) == 1, "兩次都被打斷而沒有返回：cleanup 未完成要以衍生事件記下"


def _r20_finish_owned_stages():
    """finish_owned 的 10 個段落函式（AST）：(名稱, qualname 結尾, 第一個可執行敘述的原文)。
    樹段落由 tree_stages 工廠產生（兩個 tree 共用同一份程式，所以代表格取先到的 bundle tree）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    run_side = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "_run_side")
    finish_owned = next(node for node in ast.walk(run_side)
                        if isinstance(node, ast.FunctionDef) and node.name == "finish_owned")
    tree_stages = next(node for node in ast.walk(finish_owned)
                       if isinstance(node, ast.FunctionDef) and node.name == "tree_stages")
    rows = []
    seen = set()
    for owner in (finish_owned, tree_stages):
        for node in ast.walk(owner):
            if not isinstance(node, ast.FunctionDef) or not node.name.startswith("stage_") or node.name in seen:
                continue
            seen.add(node.name)
            body = [item for item in node.body if not isinstance(item, ast.FunctionDef)
                    and not (isinstance(item, ast.Expr) and isinstance(item.value, ast.Constant))]
            first = source.splitlines()[body[0].lineno - 1].strip()
            rows.append((node.name, "." + node.name, first))
    return rows


_R20_FINISH_POINTS = {"side.release_match_paths", "side.snapshot", "side.verify_released", "side.release_result",
                      "side.cleanup", "side.cleanup_result", "side.post_bundle_tree", "side.post_runtime_tree"}


def _r20_cleanup_reports_leftover(patch, _tmp_path):
    """外部 cleanup 返回一則殘留（值違規）：side.cleanup_result 的 value 事件才有差分可看。"""
    from tools.stage3 import dut_state
    original = dut_state.cleanup_instance

    def leftover(instance, *args, **kwargs):
        return [*original(instance, *args, **kwargs), "r20 leftover"]

    patch.setattr(dut_state, "cleanup_instance", leftover)


_R20_STAGE_SETUP = {"stage_cleanup": _r20_cleanup_reports_leftover,
                    "stage_cleanup_result": _r20_cleanup_reports_leftover}


def test_r20_finish_owned_stage_list_matches_the_product_ast():
    """10 段（match_paths、snapshot、verify、release_result、cleanup、cleanup_result，加兩個 tree 的 call 與 record）。"""
    names = sorted(name for name, _suffix, _text in _r20_finish_owned_stages())
    assert names == sorted([
        "stage_match_paths", "stage_snapshot", "stage_verify", "stage_release_result", "stage_cleanup",
        "stage_cleanup_result", "stage_call", "stage_record"]), names


@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("stage", [row[0] for row in _r20_finish_owned_stages()])
def test_r20_finish_owned_stage_is_executed_a_third_time_when_both_interrupts_escape_it(
    tmp_path, monkeypatch, stage, order,
):
    """D3：兩個中斷都落在同一段自己 frame 的第一個敘述而逸出，finish_owned 的段落迴圈第三次執行該段，不走放棄路徑
    （放棄函式沒有被呼叫）；該段應有的事件與外部呼叫（cleanup）都在，判斷器沒有違反。
    三個以上中斷（模型外的已知限制）才會放棄該段。"""
    name, suffix, text = next(row for row in _r20_finish_owned_stages() if row[0] == stage)
    a, b = _r20_pair(order)
    setup = _R20_STAGE_SETUP.get(stage)
    control_dir = tmp_path / "control"
    control_dir.mkdir()
    control = _r20_run(control_dir, monkeypatch, [], setup=setup)
    cell_dir = tmp_path / "cell"
    cell_dir.mkdir()
    cell = _r20_run(cell_dir, monkeypatch, [(suffix, text, a), (suffix, text, b)], setup=setup)
    assert cell.found == [], cell.found
    assert cell.scan.next_step == 2, cell.scan.fired
    abandoned = {key: count for key, count in cell.scan.calls.items() if ".abandon_" in key}
    assert not abandoned, abandoned
    assert sum(count for key, count in cell.scan.calls.items() if key.endswith("." + name)) >= 3
    assert all(id(item) in cell.flags["cleaned"] for item in cell.flags["instances"])

    def shape(events):
        return {(row["point"], row["kind"]) for row in events
                if row["round"] == 1 and row["side"] == "A" and row["point"] in _R20_FINISH_POINTS}

    assert shape(control.events) <= shape(cell.events), shape(control.events) - shape(cell.events)
    attempts = sorted(row["attempt"] for row in cell.events
                      if row["point"] == "side.finish_owned" and row["round"] == 1 and row["side"] == "A")
    assert attempts[:2] == [1, 2], attempts
    if stage in _R20_STAGE_SETUP:
        assert ("side.cleanup_result", "value") in shape(control.events), "對照格必須有 cleanup_result 的 value 事件"


# ==== R20-02：run 層級 notes 在報告中去重（_build_report 的 _unique；不同來源的文字帶各自的來源）=========================


def _r20_missing_required_output(patch, _tmp_path):
    """必要輸出路徑多一個不存在的檔案（可攜；不依賴 symlink）：_output_files 因此追加 run note
    `required output file unavailable: missing-required`，列冊依賴補做時重跑會再追加同一則。"""
    original = ab_runner._required_output_paths

    def wrapped(manifest, sides, out_dir):
        return [*original(manifest, sides, out_dir), out_dir / "missing-required"]

    patch.setattr(ab_runner, "_required_output_paths", wrapped)


def _r20_inventory_raises(patch, _tmp_path):
    def boom(*args, **kwargs):
        raise RuntimeError("inventory walk failed")

    patch.setattr(ab_runner, "_output_files", boom)


_R20_STRAY = "required output file unavailable: missing-required"


@_settrace_only
def test_r20_notes_control_without_interrupt_keeps_the_note_once(tmp_path, monkeypatch):
    cell = _r20_run(tmp_path, monkeypatch, [], setup=_r20_missing_required_output)
    assert cell.report["notes"].count(_R20_STRAY) == 1, cell.report["notes"]


@_settrace_only
@pytest.mark.parametrize("kind", ["K", "S"])
def test_r20_single_interrupt_in_output_files_does_not_duplicate_the_run_note(tmp_path, monkeypatch, kind):
    """單一中斷落在 _output_files 的 return（out_dir 內另有一則必要輸出缺失的診斷）：列冊依賴依返回語意補做，重跑 _output_files 再追加同一則診斷；
    報告端去重後該則恰好一次（修前 2 次）。"""
    first = KeyboardInterrupt("r20") if kind == "K" else SystemExit(5)
    steps = [("_output_files", 'return sorted(files, key=lambda item: item["path"]), inventory_error', first)]
    cell = _r20_run(tmp_path, monkeypatch, steps, setup=_r20_missing_required_output)
    assert cell.found == [], cell.found
    assert cell.scan.next_step == 1
    assert cell.report["notes"].count(_R20_STRAY) == 1, cell.report["notes"]


@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("scenario", ["saved-return-violation", "all-pass"])
def test_r20_inventory_incomplete_redo_does_not_duplicate_the_run_note(tmp_path, monkeypatch, order, scenario):
    """兩次中斷：第一個落在 record_inventory 的 `inventory_recorded = True`，第二個落在 `exit_done.add("inventory_incomplete")`
    而逸出；重新進入時 record_inventory_incomplete 重做。`output file inventory incomplete` 恰好一次。"""
    a, b = _r20_pair(order)
    steps = [(".record_inventory", "inventory_recorded = True", a),
             (".common_exit", 'exit_done.add("inventory_incomplete")', b)]
    cell = _r20_run(tmp_path, monkeypatch, steps, scenario=scenario)
    assert cell.found == [], cell.found
    assert cell.scan.next_step == 2, cell.scan.fired
    assert cell.report["notes"].count("output file inventory incomplete") <= 1, cell.report["notes"]
    if scenario == "saved-return-violation":
        assert cell.report["notes"].count("output file inventory incomplete") == 1, cell.report["notes"]


@_settrace_only
@pytest.mark.parametrize("order", ["KS", "SK"])
@pytest.mark.parametrize("save_line", ["inventory_interrupt = record_guard_result", 'exit_done.add("inventory_record")'])
def test_r20_inventory_dependency_error_redo_does_not_duplicate_the_run_note(tmp_path, monkeypatch, save_line, order):
    """列冊依賴拋一般例外（依賴失敗），K 落在 `inventory_recorded = True`、第二個落在保存行（第 19 輪原序列）：
    `附件列冊未完成：RuntimeError` 恰好一次。"""
    a, b = _r20_pair(order)
    steps = [(".record_inventory", "inventory_recorded = True", a), (".common_exit", save_line, b)]
    cell = _r20_run(tmp_path, monkeypatch, steps, setup=_r20_inventory_raises)
    assert cell.found == [], cell.found
    assert cell.scan.next_step == 2, cell.scan.fired
    assert cell.report["notes"].count("附件列冊未完成：RuntimeError") == 1, cell.report["notes"]


def test_r20_scan_flags_duplicate_run_notes(tmp_path):
    """判斷器的 notes 重複檢查有獨立違反樣本（只違反這一條）。"""
    injected = KeyboardInterrupt("dup notes")
    flags = {"cleaned": [], "instances": [], "renamed_at_injection": True, "secured_at_injection": False,
             "report_attempts": {1}, "dependency_calls": []}
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    (out_dir / "ab-report.json").write_text(
        json.dumps(_scan_report_sample(verdict="INFRA_ERROR", notes=["same text", "same text"])), encoding="utf-8")
    assert _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir) == ["10:報告 notes 重複：same text"]
    (out_dir / "ab-report.json").write_text(
        json.dumps(_scan_report_sample(verdict="INFRA_ERROR", notes=["same text", "other text"])), encoding="utf-8")
    assert _scan_violations({"raised": injected}, injected, flags, [], {}, out_dir) == []


def test_r20_output_files_notes_carry_their_source_so_dedup_never_merges_distinct_facts(tmp_path):
    """D4：同一個文字不得代表兩個不同的事實。_output_files 的三則通用診斷帶各自的來源：
    不同必要路徑帶序號、不同目錄的走訪錯誤帶目錄；整個走訪失敗的文字與前者不同。"""
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    notes = []
    outside = [tmp_path / "elsewhere-1", tmp_path / "elsewhere-2"]
    ab_runner._output_files(out_dir, notes, required_paths=outside)
    assert len(notes) == len(set(notes)) and len(notes) >= 2, notes
    if os.name != "posix" or os.geteuid() == 0:
        return
    blocked = out_dir / "blocked"
    blocked.mkdir()
    other = out_dir / "other"
    other.mkdir()
    for directory in (blocked, other):
        directory.chmod(0)
    try:
        notes = []
        ab_runner._output_files(out_dir, notes, required_paths=[])
    finally:
        for directory in (blocked, other):
            directory.chmod(0o700)
    errors = [note for note in notes if note.startswith("output file inventory incomplete")]
    assert len(errors) == 2 and len(set(errors)) == 2, notes


# ==== R20-03：I9「補做被中斷」只在補做已經開始（嘗試計數已到達補做的 attempt）時成立 ======================================

_R20_I9_SECOND = ['if "value" in inventory_outcome:', "if ok:",
                  "if not isinstance(value, BaseException) or isinstance(value, Exception):",
                  'inventory_outcome["attempted"] = True', 'inventory_outcome["attempts"] = attempt']


@_settrace_only
@pytest.mark.parametrize("second_text", _R20_I9_SECOND)
@pytest.mark.parametrize("first_kind", ["K", "S"])
def test_r20_i9_second_interrupt_before_the_redo_started_is_not_a_redo_interrupted_before_entry(
    tmp_path, monkeypatch, first_kind, second_text,
):
    """第一個中斷打斷列冊依賴 attempt 1（落在依賴 `inventory` 的第一行），第二個中斷落在呼叫端 call_inventory 的
    5 行之一，補做（attempt 2）尚未開始：產品照第 15 輪第 1 項仍做 attempt 2；這些格不得記為「補做被中斷」
    （修前 10 格都被放寬，讓「不補做」的產品變異漏網），判斷器無違反。"""
    first = KeyboardInterrupt("r20 first") if first_kind == "K" else SystemExit(5)
    steps = [(".inventory", "required = _required_output_paths(manifest, state.side_results(), output)", first),
             (".call_inventory", second_text, KeyboardInterrupt("r20 second"))]
    cell = _r20_run(tmp_path, monkeypatch, steps)
    assert cell.scan.next_step == 2, cell.scan.fired
    attempts = sorted({row["attempt"] for row in cell.events
                       if row["point"] == "run.output_inventory" and row["kind"] in {"observation", "exception"}})
    assert 2 in attempts, attempts
    assert ("run.output_inventory", None, None, 2) not in cell.flags.get("redo_interrupted_before_entry", ())
    assert cell.found == [], cell.found


def test_r20_attempts_reached_reads_the_attempt_counters_from_the_stack():
    """放寬的前提是事實：嘗試計數（列冊 attempts、主來源 primary_attempts、fallback fallback_attempts）是否已到達。"""
    def frame(**local):
        return SimpleNamespace(f_locals=local, f_back=None)

    assert _scan_attempts_reached("run.output_inventory", 2, frame(inventory_outcome={"attempts": 2}))
    assert not _scan_attempts_reached("run.output_inventory", 2, frame(inventory_outcome={"attempts": 1}))
    assert _scan_attempts_reached("run.finished_at", 2, frame(finished={"primary_attempts": 2}))
    assert not _scan_attempts_reached("run.finished_at", 2, frame(finished={"primary_attempts": 1}))
    assert _scan_attempts_reached("run.finished_at_fallback", 2, frame(finished={"fallback_attempts": 2}))
    assert not _scan_attempts_reached("run.finished_at_fallback", 2, frame(finished={"primary_attempts": 2}))
    outer = SimpleNamespace(f_locals={"inventory_outcome": {"attempts": 2}}, f_back=None)
    assert _scan_attempts_reached("run.output_inventory", 2, SimpleNamespace(f_locals={}, f_back=outer))
    assert not _scan_attempts_reached("run.output_inventory", 2, None)


def test_r20_i9_relaxation_needs_the_redo_to_have_started(tmp_path):
    """反向樣本（只違反這一條）：補做的嘗試計數還沒到達補做的 attempt，即使事實紀錄沒有該 attempt 的依賴呼叫，
    也不得記為補做被中斷；計數已到達時才記（既有放寬的正例，保留）。"""
    redo = ("run.output_inventory", None, None, 2)
    frame_not_started = SimpleNamespace(f_locals={"inventory_outcome": {"attempts": 1}}, f_back=None)
    frame_started = SimpleNamespace(f_locals={"inventory_outcome": {"attempts": 2}}, f_back=None)

    def interrupted_after(frame):
        flags = {"return_redos": [redo], "dependency_calls": [], "injection_count": 1, "verified_fail": False}
        scan = SimpleNamespace(injection_frame=frame, created_output_identity=None)
        flags["injection_count"] = 1
        called = {tuple(call[:4]) for call in flags["dependency_calls"]}
        for pending in flags["return_redos"]:
            if pending not in called and _scan_attempts_reached(pending[0], pending[3], scan.injection_frame):
                flags.setdefault("redo_interrupted_before_entry", []).append(pending)
        return flags.get("redo_interrupted_before_entry", [])

    assert interrupted_after(frame_not_started) == []
    assert interrupted_after(frame_started) == [redo]
    # 沒有被記為補做被中斷時，缺少補做事件仍回 9:未補做（即使衍生結果在）。
    events = [{"point": "run.output_inventory_incomplete", "kind": "derived"}]
    assert _scan_missing_redo_violations(redo, [], events, None) == ["9:未補做 run.output_inventory attempt=2"]
    assert _scan_missing_redo_violations(redo, [redo], events, None) == []


# ==== R20-05：重入路徑封閉稽核的逐點表（AST 雙向核對）==========================================================
#
# 範圍：`ab_runner.py` 中每個提交原語呼叫（事件、例外入冊、abort、備份補記、來源補登、依賴呼叫與其包裝、guard）、
# `notes` 的 append／extend、以及外部收尾效果（遺漏就會留下殘骸或缺報告的外部呼叫：`dut_state.cleanup_instance`、
# 報告寫入 `jsonio.atomic_write_text`〔暫存檔、rename、失敗時暫存檔清除都在其內〕、`output.rmdir()`）。
# 路徑：①共同出口重新進入（最多兩次）；②guard 接住中斷後返回，呼叫端繼續或重做（含 retry_if）；③報告重試（第 2 次嘗試）；
# ④依賴返回語意的補做（列冊、結束時間、cleanup、finish_owned 各段、collect_findings 兩次嘗試）；
# ⑤finish_owned 段落放棄（每段最多 `_REDO_ATTEMPT_LIMIT` 次後才放棄；模型外的已知限制）；
# ⑥補做被中斷（兩個中斷：第一個在進入前、第二個在補做進入前）。
# 類別：A＝journal 唯一提交點判斷；B＝已保存值或旗標判斷；G＝journal 狀態（stop_run）推導；D＝發出前查 journal
# （`_event_committed`，或 cleanup 以 journal 與 traceback 推導）；E＝只重複追加 note（報告端 `_unique` 去重）；
# F＝以 attempt 或例外物件為鍵；C＝不在重入路徑上；P＝提交原語本身；X＝外部收尾效果。
# 每列：（函式 qualname，該呼叫的原文〔空白正規化，前 100 字〕，同一函式內同文第幾次出現）→（類別，理由代號）。
_R20_AUDIT_REASONS = {
    "primitive": "提交原語本身：是否重做由呼叫端決定（見各呼叫點的列）",
    "register": "來源鍵已入冊（registered_sources）就不再發；補登只補缺的來源，重做不重發",
    "count": "`_journal_count`（point、輪、側、kind）判斷已提交，重做不重發",
    "journal": "journal 唯一提交點判斷：重做時以 journal 已有的同鍵事件、原物件或已存在的 note 為準，不重發",
    "committed": "第 19 輪：發出前以 `_event_committed`（point、kind、attempt、cause_seq）查 journal，重做不重發",
    "flag": "已保存值或已進入旗標判斷：重做不重呼叫、不重發",
    "abort": "只寫 abort 碼，冪等",
    "stop_run": "journal 狀態（stop_run）推導：任何 K／S 入冊後必已 stop_run，重做直接返回；只有兩個一般例外（模型外）才會重發",
    "attempt": "以 attempt 或例外物件為鍵：每次嘗試、每個被接住的例外各一筆是設計，不是重做；驅動迴圈在入冊前就 pop，同一物件不會入冊兩次",
    "note_attempt": "note 文字含 attempt 序號與接點，各次嘗試文字不同，且每次嘗試只一則",
    "once": "不在重入路徑上：一次 run、一輪或一側只執行一次，逸出後由驅動迴圈或 finally 收尾，不再進入",
    "run_note": "只重複追加 run note：報告端 `_build_report` 以 `_unique` 去重；不同來源的同類診斷文字各帶來源（序號、目錄、路徑），不會被併掉",
    "side_note": "只重複追加側別 note：`SideResult.notes` 以 `_unique` 輸出",
    "cleanup": "第 20 輪：已進入外部的次數與上一次是否一般例外由 journal 與 traceback 推導，不用包裝層計數；包裝嘗試上限 `_REDO_ATTEMPT_LIMIT`、外部呼叫上限 `_CLEANUP_CALL_LIMIT`",
    "report": "外部收尾效果：`jsonio.atomic_write_text`（暫存檔寫入、rename、失敗時 unlink 暫存檔都在其內）；報告嘗試最多 2 次（設計 §3.8、I3 明文例外：兩次都失敗時可以沒有報告），暫存檔殘留屬已知限制一",
    "rmdir": "外部收尾效果：secure_output 拒絕不安全目錄時的 `output.rmdir()`；只在 phase==secure 執行一次，失敗由 `out_dir.rmdir` 入冊",
}
_R20_AUDIT_CLASSES = {"A", "B", "C", "D", "E", "F", "G", "P", "X"}
_R20_AUDIT_X_REASON = {"cleanup": "外部收尾效果：`dut_state.cleanup_instance`（Python 函式，吞掉一般例外）。進入前被打斷的嘗試不消耗外部呼叫，兩個中斷內仍至少呼叫一次、至多 2 次（`test_r20_cleanup_row_*`）"}
_R20_POINT_AUDIT = {
    # _SideProgress.abort
    ('_SideProgress.abort', 'self.notes.append(note)', 1): ('E', 'side_note'),
    # _emit_exception
    ('_emit_exception', 'state.journal.emit( point, kind="exception", round=round, side=side, attempt=attempt, verdict=verdic', 1): ('P', 'primitive'),
    ('_emit_exception', 'side_progress.abort(reason, side_note)', 1): ('P', 'primitive'),
    # _emit_candidate
    ('_emit_candidate', 'state.journal.emit( point, kind=kind, round=round, side=side, attempt=attempt, verdict=verdict, reas', 1): ('P', 'primitive'),
    ('_emit_candidate', 'side_progress.abort(reason_code)', 1): ('P', 'primitive'),
    # _abort_owed_note
    ('_abort_owed_note', 'progress.abort(code, note if present < owed else None)', 1): ('P', 'primitive'),
    # _record_interrupt
    ('_record_interrupt', 'state.journal.record_interrupt(exc, point, round, side, attempt)', 1): ('P', 'primitive'),
    # _backfill_interrupts
    ('_backfill_interrupts', 'state.journal.emit( point, kind="exception_backfill", round=round, side=side, attempt=attempt, verdi', 1): ('P', 'primitive'),
    # _register_product_failure
    ('_register_product_failure', '_emit_candidate(state, point, "FAIL", None, round=round, side=side, stop="none", reason_use="finding', 1): ('A', 'register'),
    # _register_safety_finding
    ('_register_safety_finding', '_emit_candidate(state, point, "FAIL", None, round=round, side=side, stop="none", reason_use="finding', 1): ('A', 'register'),
    # _emit_observation
    ('_emit_observation', 'state.journal.emit( point, kind=kind, round=round, side=side, attempt=attempt, stop="none", reason_u', 1): ('P', 'primitive'),
    # _call_dependency
    ('_call_dependency', '_record_interrupt(state, exc, point, round, side, attempt)', 1): ('F', 'attempt'),
    ('_call_dependency', '_emit_exception( state, point, exc, round=round, side=side, attempt=attempt, general_reason=general_', 1): ('F', 'attempt'),
    ('_call_dependency', '_emit_observation(state, point, round=round, side=side, attempt=attempt)', 1): ('F', 'attempt'),
    # run_ab.<locals>.secure_output
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.resolve")', 1): ('C', 'once'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.mkdir")', 1): ('C', 'once'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.lstat")', 1): ('C', 'once'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.chmod")', 1): ('C', 'once'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.lstat")', 2): ('C', 'once'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.metadata")', 1): ('C', 'once'),
    ('run_ab.<locals>.secure_output', 'output.rmdir()', 1): ('X', 'rmdir'),
    ('run_ab.<locals>.secure_output', '_record_interrupt(state, exc, "out_dir.rmdir")', 1): ('C', 'once'),
    # run_ab.<locals>.main_flow
    ('run_ab.<locals>.main_flow', '_emit_exception(state, "out_dir.chmod", chmod_error, general_reason="HARNESS_SUITE_INFRA_ERROR", gen', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append("out_dir chmod failed; verified metadata permits report finalization")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.started_at", _timestamp, now, general_reason="HARNESS_SUITE_INFRA_ERRO', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.started_at_fallback", jsonio.utc_now_iso, general_reason="HARNESS_SUIT', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.context_copy", _copy_and_verify_candidate_context, manifest, output, s', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_candidate(state, "run.context_copy", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", stop="block_side', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append(f"layer {manifest.layer} runner not delivered (5B-3)")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_candidate(state, "run.layer_guard", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", stop="block_si', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.harness_identity", _harness_identity, general_reason="HARNESS_RELEASE_', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.identity_projection", _project_harness_identity, identity, general_rea', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append("harness identity is root, privileged, or unavailable")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_candidate(state, "run.harness_identity", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", stop="b', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.boot_ticks", release_check.boot_ticks_now, general_reason="HARNESS_REL', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append("boot ticks unavailable")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.tool_revision", _tool_revision, run, root, general_reason="HARNESS_SUI', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append("tool revision unavailable")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.verify_frozen", ab_manifest.verify_frozen, manifest, general_reason="H', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_candidate(state, "run.verify_frozen", "INFRA_ERROR", reason_code, stop="block_sides")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.extend(_text(item) for item in violations)', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_observation(state, "run.verify_frozen")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.bundle_tree", ab_manifest.bundle_tree_sha256, side.bundle_dir, attempt', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.runtime_tree", ab_manifest.runtime_tree_sha256, side.bundle_dir, attem', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'state.notes.append("daemon_status_version not observed by bridge runner")', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_call_dependency( state, "run.default_probe", release_check.default_probe, general_reason="HARNESS_S', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_record_interrupt(state, exc, "runner.run_side_call", round_number, label)', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_exception(state, "runner.run_side_call", exc, round=round_number, side=label, general_reason="', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', 'progress.abort("HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt) else "HARNESS_SUITE_INFRA_ERR', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_observation(state, "runner.run_side_call", round=round_number, side=label)', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_record_interrupt(state, exc, "round.projection", round_number)', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_exception( state, "round.projection", exc, round=round_number, general_reason="HARNESS_SUITE_I', 1): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_record_interrupt(state, exc, "round.projection", round_number)', 2): ('C', 'once'),
    ('run_ab.<locals>.main_flow', '_emit_exception( state, "round.projection", exc, round=round_number, general_reason="HARNESS_SUITE_I', 2): ('C', 'once'),
    # run_ab.<locals>.guard
    ('run_ab.<locals>.guard', '_record_interrupt(state, exc, point)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.guard', '_emit_exception(state, point, exc, general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none", ', 1): ('F', 'attempt'),
    ('run_ab.<locals>.guard', '_record_interrupt(state, nested, point)', 1): ('F', 'attempt'),
    # run_ab.<locals>.repair_owned_sides
    ('run_ab.<locals>.repair_owned_sides', '_record_interrupt(state, exc, "run.finish_owned_side", progress.round, progress.label)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.repair_owned_sides', '_emit_exception(state, "run.finish_owned_side", exc, round=progress.round, side=progress.label, gene', 1): ('F', 'attempt'),
    # run_ab.<locals>.seal_incomplete_rounds
    ('run_ab.<locals>.seal_incomplete_rounds', '_emit_candidate(state, "run.run_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", stop="none"', 1): ('G', 'stop_run'),
    ('run_ab.<locals>.seal_incomplete_rounds', 'state.notes.append("planned round has no recorded completion or failure event")', 1): ('E', 'run_note'),
    # run_ab.<locals>.call_inventory
    ('run_ab.<locals>.call_inventory', '_call_dependency( state, "run.output_inventory", inventory, attempt=attempt, general_reason="HARNESS', 1): ('B', 'flag'),
    # run_ab.<locals>.record_inventory
    ('run_ab.<locals>.record_inventory', 'state.notes.append("附件列冊未完成：not attempted")', 1): ('E', 'run_note'),
    ('run_ab.<locals>.record_inventory', '_emit_candidate(state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"', 1): ('D', 'committed'),
    ('run_ab.<locals>.record_inventory', '_emit_candidate(state, "run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", stop="non', 1): ('D', 'committed'),
    ('run_ab.<locals>.record_inventory', 'state.notes.append(f"附件列冊未完成：{label}")', 1): ('E', 'run_note'),
    ('run_ab.<locals>.record_inventory', '_emit_candidate( state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR', 1): ('D', 'committed'),
    ('run_ab.<locals>.record_inventory', 'state.notes.append("output file inventory incomplete")', 1): ('A', 'journal'),
    # run_ab.<locals>.record_finished_at
    ('run_ab.<locals>.record_finished_at', '_call_dependency( state, "run.finished_at", finish_timestamp, attempt=primary_attempt, general_reaso', 1): ('B', 'flag'),
    ('run_ab.<locals>.record_finished_at', '_call_dependency( state, "run.finished_at_fallback", fallback_timestamp, attempt=fallback_attempt, g', 1): ('B', 'flag'),
    # run_ab.<locals>.common_exit
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", repair_owned_sides)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", lambda: _backfill_interrupts(state))', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_backfill_interrupts(state)', 1): ('A', 'journal'),
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", seal_incomplete_rounds)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", lambda: _call_dependency( state, "run.round_results_projection", project_ro', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_call_dependency( state, "run.round_results_projection", project_round_results, general_reason="HARN', 1): ('A', 'journal'),
    ('run_ab.<locals>.common_exit', 'guard( "run.common_exit", call_inventory, retry_if=lambda: "value" not in inventory_outcome and not ', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", record_inventory)', 1): ('F', 'attempt'),
    # run_ab.<locals>.common_exit.<locals>.record_inventory_incomplete
    ('run_ab.<locals>.common_exit.<locals>.record_inventory_incomplete', '_emit_candidate( state, "run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", stop="no', 1): ('A', 'journal'),
    ('run_ab.<locals>.common_exit.<locals>.record_inventory_incomplete', '_emit_candidate( state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR', 1): ('D', 'committed'),
    ('run_ab.<locals>.common_exit.<locals>.record_inventory_incomplete', 'state.notes.append("output file inventory incomplete")', 1): ('E', 'run_note'),
    # run_ab.<locals>.common_exit
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", record_inventory_incomplete)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'guard("run.common_exit", record_finished_at, retry_if=finished_retry_pending)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_backfill_interrupts(state)', 2): ('A', 'journal'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, exc, "run.report_backfill", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_exception(state, "run.report_backfill", exc, attempt=report_attempt, general_reason="HARNESS_S', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'state.notes.append(f"報告收尾第 {report_attempt} 次失敗：run.report_backfill: {label}")', 1): ('F', 'note_attempt'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, nested, "run.report_backfill", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_observation(state, "run.result_reduce", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, exc, "run.result_reduce", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_exception(state, "run.result_reduce", exc, attempt=report_attempt, general_reason="HARNESS_SUI', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, nested, "run.result_reduce", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_backfill_interrupts(state)', 3): ('A', 'journal'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, fallback_exc, "run.result_reduce_fallback", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_exception(state, "run.result_reduce_fallback", fallback_exc, attempt=report_attempt, general_r', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'state.notes.append(f"報告收尾第 {report_attempt} 次失敗：run.result_reduce_fallback: {label}")', 1): ('F', 'note_attempt'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, nested, "run.result_reduce_fallback", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_observation(state, "run.report_build", attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_observation(state, report_point, attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'jsonio.atomic_write_text(report_path, serialized)', 1): ('X', 'report'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, exc, report_point, attempt=report_attempt)', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', '_emit_exception( state, report_point, exc, attempt=report_attempt, general_reason="HARNESS_SUITE_INF', 1): ('F', 'attempt'),
    ('run_ab.<locals>.common_exit', 'state.notes.append(f"報告收尾第 {report_attempt} 次失敗：{report_point}: {label}")', 1): ('F', 'note_attempt'),
    ('run_ab.<locals>.common_exit', '_record_interrupt(state, nested, report_point, attempt=report_attempt)', 1): ('F', 'attempt'),
    # run_ab
    ('run_ab', '_emit_exception(state, "run.unhandled", escaped, general_reason="HARNESS_SUITE_INFRA_ERROR", general', 1): ('B', 'flag'),
    ('run_ab', 'state.notes.append(f"A/B 執行器例外：{label}")', 1): ('B', 'flag'),
    ('run_ab', '_emit_exception(state, "run.common_exit", escaped, general_reason="HARNESS_SUITE_INFRA_ERROR", gener', 1): ('F', 'attempt'),
    ('run_ab', '_record_interrupt(state, exc, _DRIVER_POINTS[phase])', 1): ('F', 'attempt'),
    # _compare_round.<locals>.call
    ('_compare_round.<locals>.call', '_call_dependency( state, point, function, *args, round=round_number, attempt=1, general_reason="HARN', 1): ('C', 'once'),
    ('_compare_round.<locals>.call', 'progress.notes.append(f"comparator failed: {point}: {label}")', 1): ('C', 'once'),
    # _compare_round
    ('_compare_round', '_record_diff_safety(state, diff, round_number, report_refs)', 1): ('C', 'once'),
    # _compare_round.<locals>.collect_product_failures
    ('_compare_round.<locals>.collect_product_failures', '_register_t7_rows(state, rows, round_number, report_refs)', 1): ('C', 'once'),
    # _compare_round
    ('_compare_round', '_emit_candidate(state, "round.combine", verdict, reason, round=round_number, stop="none", reason_use', 1): ('C', 'once'),
    # _record_diff_safety
    ('_record_diff_safety', '_register_safety_finding(state, token, report_ref=report_refs.get(side) if side is not None else Non', 1): ('A', 'register'),
    # _register_t7_rows
    ('_register_t7_rows', '_register_product_failure(state, { **(row if isinstance(row, Mapping) else {"row": row}), "round": r', 1): ('A', 'register'),
    # _recover_round_sources
    ('_recover_round_sources', '_record_diff_safety(state, progress.diff, progress.round, progress.report_refs, backfill=True)', 1): ('A', 'register'),
    ('_recover_round_sources', '_register_t7_rows(state, progress.t7_rows, progress.round, progress.report_refs, backfill=True)', 1): ('A', 'register'),
    # _run_side.<locals>.dependency
    ('_run_side.<locals>.dependency', '_call_dependency( state, point, function, *args, round=round_number, side=label, attempt=attempt, ge', 1): ('B', 'flag'),
    # _run_side.<locals>.finish_owned.<locals>.stage_match_paths
    ('_run_side.<locals>.finish_owned.<locals>.stage_match_paths', 'dependency( "side.release_match_paths", "release_match_paths", normalized_match_paths, reason="HARNE', 1): ('B', 'flag'),
    # _run_side.<locals>.finish_owned.<locals>.stage_snapshot
    ('_run_side.<locals>.finish_owned.<locals>.stage_snapshot', 'dependency("side.snapshot", "snapshot", snapshot_endpoints, reason="HARNESS_RELEASE_UNCONFIRMED")', 1): ('B', 'flag'),
    # _run_side.<locals>.finish_owned.<locals>.stage_verify
    ('_run_side.<locals>.finish_owned.<locals>.stage_verify', 'dependency("side.verify_released", "verify_released", verify_released, reason="HARNESS_RELEASE_UNCON', 1): ('B', 'flag'),
    # _run_side.<locals>.finish_owned.<locals>.stage_release_result
    ('_run_side.<locals>.finish_owned.<locals>.stage_release_result', '_emit_observation(state, "side.release_result", round=round_number, side=label)', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.stage_release_result', '_emit_candidate( state, "side.release_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=r', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.stage_release_result', '_abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", "release unconfirmed", owed)', 1): ('A', 'count'),
    # _run_side.<locals>.finish_owned.<locals>.stage_cleanup.<locals>.cleanup_instance
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup.<locals>.cleanup_instance', 'dut_state.cleanup_instance(instance)', 1): ('X', 'cleanup'),
    # _run_side.<locals>.finish_owned.<locals>.stage_cleanup
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup', 'dependency( "side.cleanup", "cleanup", cleanup_instance, reason="HARNESS_RELEASE_UNCONFIRMED", attem', 1): ('D', 'cleanup'),
    # _run_side.<locals>.finish_owned.<locals>.stage_cleanup_result
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup_result', '_emit_candidate( state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=r', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup_result', '_abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", cleanup_note, owed)', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup_result', '_emit_candidate( state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=r', 2): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.stage_cleanup_result', 'progress.abort("HARNESS_RELEASE_UNCONFIRMED")', 1): ('B', 'abort'),
    # _run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_call
    ('_run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_call', 'dependency(tree_point, tree_point, tree_digest, reason="HARNESS_MANIFEST_DRIFT")', 1): ('B', 'flag'),
    # _run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_record
    ('_run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_record', '_emit_candidate( state, tree_point, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", round=round_number, sid', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_record', '_abort_owed_note(progress, "HARNESS_MANIFEST_DRIFT", "bundle tree changed during side", owed)', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_record', '_emit_candidate( state, unverified_point, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", round=round_numbe', 1): ('A', 'count'),
    ('_run_side.<locals>.finish_owned.<locals>.tree_stages.<locals>.stage_record', 'progress.abort("HARNESS_MANIFEST_DRIFT")', 1): ('B', 'abort'),
    # _run_side.<locals>.finish_owned
    ('_run_side.<locals>.finish_owned', '_record_interrupt(state, exc, point, round_number, label, stage_attempt)', 1): ('F', 'attempt'),
    ('_run_side.<locals>.finish_owned', '_emit_exception( state, point, exc, round=round_number, side=label, attempt=stage_attempt, general_r', 1): ('F', 'attempt'),
    # _run_side.<locals>.collect_findings_once
    ('_run_side.<locals>.collect_findings_once', '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 1): ('F', 'attempt'),
    ('_run_side.<locals>.collect_findings_once', '_emit_exception( state, "side.collect_findings_projection", exc, round=round_number, side=label, gen', 1): ('F', 'attempt'),
    ('_run_side.<locals>.collect_findings_once', '_register_side_findings(state, progress, progress.found, progress.findings_report_ref or "", backfil', 1): ('A', 'register'),
    ('_run_side.<locals>.collect_findings_once', '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 2): ('F', 'attempt'),
    ('_run_side.<locals>.collect_findings_once', '_emit_exception( state, "side.collect_findings_projection", exc, round=round_number, side=label, gen', 2): ('F', 'attempt'),
    # _run_side
    ('_run_side', 'dependency("side.started_at", "started_at", _timestamp, now, reason="HARNESS_SUITE_INFRA_ERROR")', 1): ('C', 'once'),
    ('_run_side', 'dependency( "side.verify_frozen", "verify_frozen", ab_manifest.verify_frozen, manifest, reason="HARN', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.verify_frozen", "INFRA_ERROR", reason, round=round_number, side=label, ', 1): ('C', 'once'),
    ('_run_side', 'progress.abort(reason, "; ".join(_text(item) for item in violations))', 1): ('C', 'once'),
    ('_run_side', 'dependency("side.pre_bundle_tree", "pre_bundle_tree", ab_manifest.bundle_tree_sha256, side.bundle_di', 1): ('C', 'once'),
    ('_run_side', 'dependency("side.pre_runtime_tree", "pre_runtime_tree", ab_manifest.runtime_tree_sha256, side.bundle', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.pre_bundle_tree", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT", round=round_', 1): ('C', 'once'),
    ('_run_side', 'progress.abort("HARNESS_MANIFEST_DRIFT", "bundle tree changed before side")', 1): ('C', 'once'),
    ('_run_side', 'dependency("side.fresh_instance", "fresh_instance", acquire_instance, reason="HARNESS_DUT_NOT_CLEAN"', 1): ('C', 'once'),
    ('_run_side', 'dependency( "side.verify_clean", "verify_clean", dut_state.verify_clean, manifest, instance, side, r', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.verify_clean", "INFRA_ERROR", "HARNESS_DUT_NOT_CLEAN", round=round_numb', 1): ('C', 'once'),
    ('_run_side', 'progress.abort("HARNESS_DUT_NOT_CLEAN", "; ".join(_text(item) for item in violations))', 1): ('C', 'once'),
    ('_run_side', 'dependency( "side.suite", "suite", run_suite, reason="HARNESS_SUITE_INFRA_ERROR", harness_reason=Tru', 1): ('C', 'once'),
    ('_run_side', 'progress.notes.extend(suite_run.notes)', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.suite_status", "INFRA_ERROR", code, round=round_number, side=label, sto', 1): ('C', 'once'),
    ('_run_side', 'progress.abort(code, "; ".join(suite_run.notes))', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.suite_status", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", round=round_', 1): ('C', 'once'),
    ('_run_side', 'progress.abort("HARNESS_SUITE_INFRA_ERROR", f"unsupported suite status: {suite_run.status!r}")', 1): ('C', 'once'),
    ('_run_side', '_emit_observation(state, "side.suite_status", round=round_number, side=label)', 1): ('C', 'once'),
    ('_run_side', 'dependency( "side.verify_identity", "verify_identity", suites.verify_run_identity, manifest, side, s', 1): ('C', 'once'),
    ('_run_side', '_emit_candidate(state, "side.verify_identity", "INFRA_ERROR", "HARNESS_ARTIFACT_MISMATCH", round=rou', 1): ('C', 'once'),
    ('_run_side', 'progress.abort("HARNESS_ARTIFACT_MISMATCH", "; ".join(identity_violations))', 1): ('C', 'once'),
    ('_run_side', '_record_interrupt(state, exc, "runner.run_side_call", round_number, label)', 1): ('C', 'once'),
    ('_run_side', '_emit_exception(state, "runner.run_side_call", exc, round=round_number, side=label, general_reason="', 1): ('C', 'once'),
    ('_run_side', '_record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)', 1): ('F', 'attempt'),
    ('_run_side', '_emit_exception(state, "side.collect_findings_projection", exc, round=round_number, side=label, gene', 1): ('F', 'attempt'),
    ('_run_side', '_record_interrupt(state, exc, "side.finish_owned", round_number, label)', 1): ('F', 'attempt'),
    ('_run_side', '_emit_exception( state, "side.finish_owned", exc, round=round_number, side=label, general_reason="HA', 1): ('F', 'attempt'),
    ('_run_side', 'dependency( "side.finished_at", "finished_at", _timestamp, now, reason="HARNESS_SUITE_INFRA_ERROR", ', 1): ('C', 'once'),
    # _collect_findings
    ('_collect_findings', '_record_interrupt(state, exc, "side.collect_findings", progress.round, progress.label, attempt)', 1): ('F', 'attempt'),
    ('_collect_findings', '_emit_exception(state, "side.collect_findings", exc, round=progress.round, side=progress.label, atte', 1): ('F', 'attempt'),
    ('_collect_findings', 'progress.abort(reason, "side findings collection interrupted")', 1): ('F', 'attempt'),
    ('_collect_findings', '_emit_observation(state, "side.collect_findings", round=progress.round, side=progress.label, attempt', 1): ('F', 'attempt'),
    ('_collect_findings', 'progress.notes.append(f"{progress.label} side findings unavailable after two attempts")', 1): ('F', 'note_attempt'),
    ('_collect_findings', '_register_side_findings(state, progress, found, report_ref)', 1): ('A', 'register'),
    # _register_side_findings
    ('_register_side_findings', '_register_product_failure(state, row, point="side.collect_findings", round=progress.round, side=prog', 1): ('A', 'register'),
    ('_register_side_findings', '_register_safety_finding(state, token, report_ref=report_ref, point="side.collect_findings", round=p', 1): ('A', 'register'),
    # _output_files
    ('_output_files', 'notes.append(f"required output file is outside out_dir or has an invalid path: #{required_index}")', 1): ('E', 'run_note'),
    # _output_files.<locals>.onerror
    ('_output_files.<locals>.onerror', 'notes.append(f"output file inventory incomplete: {_safe_type_name(exc)}: {failed_text}")', 1): ('E', 'run_note'),
    # _output_files
    ('_output_files', 'notes.append(f"output symlink or non-directory omitted: {_relative_text(path, out_dir)}")', 1): ('E', 'run_note'),
    ('_output_files', 'notes.append(f"output directory unavailable: {_relative_text(path, out_dir)}")', 1): ('E', 'run_note'),
    ('_output_files', 'notes.append(f"output symlink or non-regular file omitted: {_relative_text(path, out_dir)}")', 1): ('E', 'run_note'),
    ('_output_files', 'notes.append(f"output file could not be inventoried: {_relative_text(path, out_dir)}")', 1): ('E', 'run_note'),
    ('_output_files', 'notes.append(f"output file inventory incomplete: {_safe_type_name(exc)}")', 1): ('E', 'run_note'),
    ('_output_files', 'notes.append(f"required output file unavailable: {relative}")', 1): ('E', 'run_note'),
    # _copy_candidate_context
    ('_copy_candidate_context', 'notes.append("candidate context changed after manifest load")', 1): ('C', 'once'),
}


_R20_AUDIT_CALLEES = {
    "_emit_exception", "_emit_candidate", "_emit_observation", "_abort_owed_note", "_record_interrupt",
    "_backfill_interrupts", "_register_product_failure", "_register_safety_finding", "_register_side_findings",
    "_record_diff_safety", "_register_t7_rows", "_call_dependency", "dependency", "guard",
}


def _r20_audit_kind(call):
    """提交原語、note 寫入或外部收尾效果的呼叫回傳類型，否則 None。"""
    func = call.func
    parts = []
    node = func
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if not isinstance(node, ast.Name):
        return None
    parts.append(node.id)
    dotted = ".".join(reversed(parts))
    last = parts[0]
    if isinstance(func, ast.Name) and dotted in _R20_AUDIT_CALLEES:
        return "primitive"
    if last in {"emit", "record_interrupt"} and "journal" in dotted:
        return "primitive"
    if last == "abort" and isinstance(func, ast.Attribute):
        return "primitive"
    if dotted.endswith(("notes.append", "notes.extend")):
        return "note"
    if dotted in {"dut_state.cleanup_instance", "jsonio.atomic_write_text"} or last == "rmdir":
        return "external"
    return None


def _r20_audit_points(source):
    """AST 求得全部登錄點：{(qualname, 正規化原文前 100 字, 同函式內第幾次): (類型, 行號)}。"""
    tree = ast.parse(source)
    points = {}
    seen = {}

    def walk(node, stack):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                walk(child, [*stack, (child.name, True)])
                continue
            if isinstance(child, ast.ClassDef):
                walk(child, [*stack, (child.name, False)])
                continue
            if isinstance(child, ast.Call):
                kind = _r20_audit_kind(child)
                if kind is not None:
                    qualname = ""
                    for index, (name, _is_function) in enumerate(stack):
                        if index:
                            qualname += ".<locals>." if stack[index - 1][1] else "."
                        qualname += name
                    text = re.sub(r"\s+", " ", ast.get_source_segment(source, child)).strip()[:100]
                    key = (qualname or "<module>", text)
                    seen[key] = seen.get(key, 0) + 1
                    points[(*key, seen[key])] = (kind, child.lineno)
            walk(child, stack)

    walk(tree, [])
    return points


def _r20_audit_problems(source, table):
    """雙向核對：產品中的點必須都在表中；表中每列必須恰好對應一個點；類別與理由代號合法。"""
    points = _r20_audit_points(source)
    problems = []
    problems.extend(("未登錄的點", key) for key in points if key not in table)
    problems.extend(("表列沒有對應的點", key) for key in table if key not in points)
    for key, (category, reason) in table.items():
        if category not in _R20_AUDIT_CLASSES or (reason not in _R20_AUDIT_REASONS and reason != "cleanup"):
            problems.append(("類別或理由代號不合法", key))
        kind = points.get(key, (None,))[0]
        if kind == "external" and category != "X":
            problems.append(("外部收尾效果必須歸 X", key))
        if kind == "note" and category not in {"A", "B", "C", "E", "F"}:
            problems.append(("note 寫入的類別不合法", key))
    return problems


def test_r20_point_audit_table_matches_the_product_ast():
    """逐點表與 `ab_runner.py` 的 AST 雙向一致；點數以表為準。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    assert _r20_audit_problems(source, _R20_POINT_AUDIT) == []
    points = _r20_audit_points(source)
    assert len(points) == len(_R20_POINT_AUDIT)
    by_kind = {}
    for kind, _line in points.values():
        by_kind[kind] = by_kind.get(kind, 0) + 1
    assert by_kind == {"primitive": 156, "note": 29, "external": 3}, by_kind
    by_class = {}
    for category, _reason in _R20_POINT_AUDIT.values():
        by_class[category] = by_class.get(category, 0) + 1
    assert by_class == {"A": 25, "B": 12, "C": 70, "D": 5, "E": 13, "F": 51, "G": 1, "P": 8, "X": 3}, by_class


def test_r20_point_audit_rejects_an_unregistered_commit_point_and_a_dropped_row():
    """反向樣本：新增一個未登錄的提交點會紅；刪掉一列會紅；多出一列對不到點也會紅。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    added = source + "\n\ndef _r20_sample_unregistered(state):\n    _emit_observation(state, \"sample.point\")\n"
    problems = _r20_audit_problems(added, _R20_POINT_AUDIT)
    assert problems == [("未登錄的點", ("_r20_sample_unregistered", '_emit_observation(state, "sample.point")', 1))]
    added_note = source + "\n\ndef _r20_sample_note(state):\n    state.notes.append(\"sample\")\n"
    assert [kind for kind, _key in _r20_audit_problems(added_note, _R20_POINT_AUDIT)] == ["未登錄的點"]
    key = next(iter(_R20_POINT_AUDIT))
    dropped = {item: value for item, value in _R20_POINT_AUDIT.items() if item != key}
    assert _r20_audit_problems(source, dropped) == [("未登錄的點", key)]
    extra = {**_R20_POINT_AUDIT, ("_r20_missing", "_emit_observation(state)", 1): ("P", "primitive")}
    assert _r20_audit_problems(source, extra) == [("表列沒有對應的點", ("_r20_missing", "_emit_observation(state)", 1))]
    primitive = next(item for item, value in _R20_POINT_AUDIT.items() if value[0] == "P")
    wrong = {**_R20_POINT_AUDIT, primitive: ("Z", "primitive")}
    assert [kind for kind, _key in _r20_audit_problems(source, wrong)] == ["類別或理由代號不合法"]


def test_r20_external_closing_effects_are_listed_in_class_x():
    """外部收尾效果：cleanup_instance、報告寫入、rmdir 各一個點，且都歸 X（遺漏會留下殘骸或缺報告）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    externals = {key: value for key, value in _r20_audit_points(source).items() if value[0] == "external"}
    assert sorted(key[1] for key in externals) == [
        "dut_state.cleanup_instance(instance)", "jsonio.atomic_write_text(report_path, serialized)", "output.rmdir()"]
    assert all(_R20_POINT_AUDIT[key][0] == "X" for key in externals)


def test_r20_note_rows_in_class_e_flow_through_a_unique_at_the_report():
    """E 類的前提（報告端 `_unique` 去重）逐點核對：run 層級 note 經 `_build_report` 的 `_unique(notes)`，
    側別 note 經 `SideResult.notes`；run 層級 note 的文字不得被併掉不同來源（路徑、序號、目錄在文字內）。"""
    source = Path(_AB_RUNNER_CODE_FILE).read_text(encoding="utf-8")
    tree = ast.parse(source)
    build = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "_build_report")
    assert any(isinstance(node, ast.Assign) and ast.unparse(node.targets[0]) == "report_notes"
               and ast.unparse(node.value) == "_unique(notes)" for node in ast.walk(build))
    progress = next(node for node in ast.walk(tree) if isinstance(node, ast.ClassDef) and node.name == "_SideProgress")
    result = next(node for node in progress.body if isinstance(node, ast.FunctionDef) and node.name == "result")
    assert any(isinstance(node, ast.keyword) and node.arg == "notes" and "_unique(self.notes" in ast.unparse(node.value)
               for node in ast.walk(result))
    receivers = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and _r20_audit_kind(node) == "note":
            receivers[node.lineno] = ast.unparse(node.func.value)
    points = _r20_audit_points(source)
    for key, (category, _reason) in _R20_POINT_AUDIT.items():
        point = points[key]
        if point[0] != "note" or category != "E":
            continue
        receiver = receivers[point[1]]
        assert receiver in {"state.notes", "notes", "self.notes"}, (key, receiver)
        if receiver == "notes":
            assert key[0].startswith("_output_files"), key
        if receiver == "self.notes":
            assert key[0] == "_SideProgress.abort" and _R20_POINT_AUDIT[key][1] == "side_note", key
    calls = [ast.unparse(node) for node in ast.walk(tree) if isinstance(node, ast.Call)
             and ast.unparse(node.func) == "_output_files"]
    assert calls and all(call.startswith("_output_files(output, state.notes,") for call in calls), calls


@_settrace_only
@pytest.mark.parametrize("kind", ["K", "S"])
def test_r20_cleanup_general_failure_whose_handling_is_interrupted_keeps_the_head_behavior(tmp_path, monkeypatch, kind):
    """1 次中斷的格（預期與修前相同）：外部 cleanup 以一般例外失敗（cleanup-failure 情境的 B 側），入冊該例外時
    （journal 已提交、`side_note` 尚未算完）被打斷；段落重做時外部再呼叫一次（共 2 次，與修前相同），
    判斷器不得誤報。事件序列固定：attempt 1 的一般例外、段落故障、attempt 2 的觀察（注入只有一次）。"""
    first = KeyboardInterrupt("r20") if kind == "K" else SystemExit(5)
    cell = _r20_run(tmp_path, monkeypatch, [("_emit_exception", 'side_note = f"{point} raised {label}"', first)],
                    scenario="cleanup-failure")
    assert cell.found == [], cell.found
    shape = [(row["kind"], row["attempt"]) for row in cell.events
             if row["point"] in {"side.cleanup", "side.finish_owned"} and row["round"] == 1 and row["side"] == "B"]
    assert shape == [("exception", 1), ("exception", 1), ("observation", 2)], shape
    assert len([call for call in cell.flags["dependency_calls"] if call[:3] == ("side.cleanup", 1, "B")]) == 2
