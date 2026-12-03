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
import errno
import hashlib
import io
import json
import os
import re
import stat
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

    產品在 cleanup 被注入故障時依 §3.4 保留目錄（不重試 cleanup）；這是產品語意，不改。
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
        _oracle_event(3, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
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
        _oracle_event(4, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.cleanup_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=3),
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
        _oracle_event(3, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                      point="side.cleanup_result", kind="derived", stop="block_sides",
                      use="round_abort", cause_seq=2),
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
        precondition = rule["precondition"]
        stops = []
        if precondition is not None:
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
        for derived in rule["derived"]:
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
                # 列冊依賴沒有被呼叫：不論故障型別，列冊都未確認完整（§3.5 列冊列、§3.6 最後一列）。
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
        own_collected = rule["precondition"] is None and rule["inject"] != "runner.collect_findings_projection"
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
    """I9：每個已建立的實例都嘗試釋放與 cleanup，每個外部收尾步驟至多一次、cleanup 恰一次。

    ``lost_observation`` 是本格注入「依賴已回傳後觀測失敗」的 (point, side, round)：該步外部呼叫
    已發生（cleanup spy 仍計一次），但成功觀測被故障取代，事件數為 0。
    """
    assert sorted(created) == sorted(set(created)), created
    assert sorted(cleaned) == sorted(created), (created, cleaned)
    for label, round_number in created:
        def count(point):
            # 只數「該步的嘗試」：成功觀測或例外；同一接點名的值違規候選（如 tree 漂移）不算嘗試。
            return sum(1 for event in events if event["point"] == point
                       and event["kind"] in {"observation", "exception", "exception_backfill"}
                       and event["side"] == label and event["round"] == round_number)
        for point in ("side.release_match_paths", "side.cleanup", "side.post_bundle_tree",
                      "side.post_runtime_tree"):
            expected = 0 if lost_observation == (point, label, round_number) else 1
            assert count(point) == expected, (label, round_number, point, count(point))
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
    precondition = rule["precondition"]
    if precondition is not None:
        pre_exception, _pre_type = _differential_exception(precondition["kind"])
        _inject_exception_at(monkeypatch, env, precondition["inject"], pre_exception,
                             round_number=precondition["round"],
                             side_label=rule["side"] if precondition["round"] is not None else None,
                             attempt_number=precondition["attempt"])
        if not isinstance(pre_exception, Exception):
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
    其他 T6 程式）。該段在第 2 次失敗後放棄；最終 verdict 不是 PASS、報告有寫出、兩筆故障事件
    （``side.finish_owned`` attempt 1 與 2）都在 events，且該 instance 的其餘收尾步驟（cleanup、tree 核對）
    仍執行（I9）。多事件表的 ``finish-stage-fails-twice-then-abandoned`` 是同一機制的 value 版本。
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
    assert not any(event["point"] == target for event in report["events"])
    rows = []
    if stage == "derived-release-result":
        rows.append(_xf("runtime-error", "side.snapshot", "HARNESS_RELEASE_UNCONFIRMED", "block_sides",
                        "round_abort", r=1, s="A"))
        rows[-1]["exception_type"] = "HarnessError"
    rows.append(_xf(first, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
                    r=1, s="A", attempt=1))
    rows.append(_xf(second, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort",
                    r=1, s="A", attempt=2))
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
        _xinventory(cause=3),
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
        _xinventory(cause="FAULT"),
    ], [("value", "inventory", None, None), ("t6", "emit", "run.output_inventory", K, None, None)],
        prestate="F", rethrow=1),
    _scenario("finish-stage-fails-twice-then-abandoned", [
        _xf(K, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A"),
        _xf(S, "side.finish_owned", "HARNESS_SUITE_INFRA_ERROR", "block_sides", "round_abort", r=1, s="A",
            attempt=2),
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
    expected = _oracle_rows(_expand_rows(scenario["rows"], env))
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
    if isinstance(injected, Exception):
        _run(tmp_path, env)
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


def test_r11_report_disk_known_limit_interrupt_after_rename_at_report_catch_first_statement(tmp_path, monkeypatch):
    """分類：已知限制（2026-12-03 編排者裁決 OD-112；§3.9 已知限制的界線）。

    第 1 次報告嘗試用真實 atomic_write_text 完成 rename 後立刻拋 K（K 在 rename 之後到達）；報告 catch 捕捉 K
    時，K′ 在第一個敘述到達（_record_interrupt 收到 K 時拋 K′，作法同 known_limit_boundary）。
    磁碟上此時是 PASS 報告，屬已知限制；PASS 證據須同時有 run_ab 正常返回（CLI 結束碼 0）。
    斷言：run_ab 拋 K′（非一般例外）、沒有回傳結果物件、ab-report.json 存在且 verdict 為 PASS。
    若日後改了寫檔順序（例如先返回再寫檔），這格會變紅（變異 report-return-before-write）。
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
    _assert_disk_pass_without_result(tmp_path, excinfo, outcome)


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
# 已知來源（2026-12-03「T6-1 第 11 輪」裁決第 2 項）：T5B SuiteRun.notes、T3 verify_frozen 違規字串。
_R11_02_KNOWN_PREFIXES = (
    "run_side:",
    "endpoints.json write failed:",
    "required cases invalid:",
    "trusted pair map invalid:",
)
_R11_02_NOTE_PATH = re.compile(r"^\$\.(notes|sides\[\d+\]\.notes|rounds\[\d+\]\.notes)\[\d+\]$")


def _sentinel_occurrences(value, path="$"):
    found = []
    if isinstance(value, dict):
        for key, item in value.items():
            found += _sentinel_occurrences(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            found += _sentinel_occurrences(item, f"{path}[{index}]")
    elif isinstance(value, str) and "r11-leak" in value:
        found.append((path, value))
    return found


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


def test_r11_02_dependency_returned_exception_text_is_pinned_to_known_sources(tmp_path, monkeypatch):
    """R11-02 已知缺口（2026-12-03「T6-1 第 11 輪」裁決第 2 項；來源端由排在 T6-1 之後的 T5B／T3 小 PR 修）。

    以帶絕對路徑與假密碼的哨兵，從兩種路徑注入：穿越 T6 邊界的例外（比較器、release snapshot），以及
    依賴自己捕捉後放進正常回傳的文字（T5B run_side 內部例外、endpoints 寫入失敗；T3 verify_frozen 的
    required cases 與 trusted pair map detail）。掃描整份報告 JSON，以 JSON 路徑加字串開頭記錄每一處：
    - T6 自己產生的欄位都不得有哨兵；
    - 哨兵只容許出現在 notes（頂層、側別、輪），且字串開頭必須是兩個已知來源的四個開頭之一；
    - 四個開頭現在都確實帶有哨兵（釘住現狀；來源端修好後這支測試會紅，提醒更新）。
    不整批略過任何欄位：每一處都逐一比對路徑與開頭。
    """
    observed_prefixes = set()
    for name, install in _r11_02_scenarios():
        with monkeypatch.context() as patch:
            cell = tmp_path / name
            cell.mkdir()
            env = _env(cell)
            kwargs = install(patch, env)
            result = _run(cell, env, out_dir=cell / "out", **kwargs)
            report = json.loads(Path(result.report_path).read_text(encoding="utf-8"))
        for path, text in _sentinel_occurrences(report):
            prefix = next((item for item in _R11_02_KNOWN_PREFIXES if text.startswith(item)), None)
            assert prefix is not None and _R11_02_NOTE_PATH.match(path), (name, path, text[:60])
            observed_prefixes.add(prefix)
    assert observed_prefixes == set(_R11_02_KNOWN_PREFIXES), observed_prefixes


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
        if connection == "b-suite-report" and order == "two-interrupts"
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
        assert derived_release["cause_seq"] == verify_k["seq"]
        assert verify_k["seq"] < derived_release["seq"] < cleanup_s["seq"]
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
            _oracle_event(4, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED", round=1, side="A",
                          point="side.cleanup_result", kind="derived", stop="block_sides",
                          use="round_abort", cause_seq=3),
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
