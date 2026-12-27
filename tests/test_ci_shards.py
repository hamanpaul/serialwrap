"""CI 測試分批（scripts/ci/shard_tests.py、scripts/ci/pytest_shard.py）的契約測試。

要守住的一件事：每一支收集到的測試在每種環境恰好執行一次；漏跑、重複、缺報告、空批、收集錯誤、失敗或取消都必須讓匯總失敗。
"""
from __future__ import annotations

import copy
import json
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable]

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.ci import exclusions  # noqa: E402
from scripts.ci import shard_tests as st  # noqa: E402

WEIGHTS_JSON = ROOT / "scripts/ci/test_weights.json"
COMMIT = "a" * 40

# nodeid 的難處：參數內含 `::`、`[`、空白、反斜線、換行跳脫、非 ASCII；類別巢狀。
TRICKY = [
    "tests/test_a.py::test_plain",
    "tests/test_a.py::test_param[tcp://[::1]:48700-::1]",
    "tests/test_a.py::test_param[a::b.c]",
    "tests/test_a.py::test_param[C:\\Users\\x y-1]",
    "tests/test_a.py::test_param[use std::os::unix;\\n-os-module]",
    "tests/test_a.py::test_param[中文 參數]",
    "tests/test_a.py::test_param[\U0001f600\ud800\x7f]",
    "tests/sub/test_b.py::TestOuter::TestInner::test_deep[x::y]",
    "tests/sub/test_b.py::TestOuter::test_shallow",
    "tests/sub/test_b.py::test_param[a\x00b]",
]


def _weights(default=1.0, files=None, units=None) -> st.Weights:
    return st.Weights(default_test_s=default, files=dict(files or {}), units=dict(units or {}))


def _suite(files: int, per_file: int) -> list[str]:
    return [f"tests/test_f{f:02d}.py::test_{i}" for f in range(files) for i in range(per_file)]


# ---------------------------------------------------------------- 1. nodeid 拆解與 junit 對應


@pytest.mark.memory_only
def test_nodeid_file_and_unit_ignore_separators_inside_parameters():
    assert [st.nodeid_file(n) for n in TRICKY] == ["tests/test_a.py"] * 7 + ["tests/sub/test_b.py"] * 3
    assert [st.nodeid_unit(n) for n in TRICKY] == [
        "tests/test_a.py::test_plain",
        *["tests/test_a.py::test_param"] * 6,
        "tests/sub/test_b.py::TestOuter",
        "tests/sub/test_b.py::TestOuter",
        "tests/sub/test_b.py::test_param",
    ]


@pytest.mark.memory_only
def test_nodeid_file_normalizes_windows_separator_only_in_the_path():
    """路徑分隔正規化只動檔案部分；參數內的反斜線是測試身分的一部分，不得改寫。"""
    nodeid = "tests\\sub\\test_b.py::test_x[C:\\dir]"
    assert st.nodeid_file(nodeid) == "tests/sub/test_b.py"
    assert st.nodeid_unit(nodeid) == "tests/sub/test_b.py::test_x"
    assert st.junit_key(nodeid) == ("tests.sub.test_b", "test_x[C:\\dir]")


@pytest.mark.memory_only
@pytest.mark.parametrize("nodeid", TRICKY, ids=range(len(TRICKY)))
def test_junit_key_matches_pytest_junitxml(nodeid):
    """匯總 job 不安裝 pytest，junit 名稱規則自行實作；此處逐字對照 pytest 本身的規則。"""
    from _pytest.junitxml import bin_xml_escape, mangle_test_address

    names = mangle_test_address(nodeid)
    assert st.junit_key(nodeid) == (".".join(names[:-1]), bin_xml_escape(names[-1]))


# ---------------------------------------------------------------- 2. 分批


@pytest.mark.memory_only
def test_plan_covers_every_nodeid_exactly_once_and_keeps_collection_order():
    nodeids = _suite(23, 7) + TRICKY
    plan = st.build_plan(nodeids, _weights(), 5)
    assert len(plan.shards) == 5 and all(plan.shards)
    assert Counter(n for shard in plan.shards for n in shard) == Counter(nodeids)
    order = {n: i for i, n in enumerate(nodeids)}
    for shard in plan.shards:
        assert [order[n] for n in shard] == sorted(order[n] for n in shard)


@pytest.mark.memory_only
def test_plan_is_deterministic_and_independent_of_weight_file_order():
    nodeids = _suite(30, 3)
    files = {f"tests/test_f{i:02d}.py": float((i * 7) % 11) for i in range(30)}
    first = st.build_plan(nodeids, _weights(files=files), 4)
    again = st.build_plan(list(nodeids), _weights(files=dict(reversed(files.items()))), 4)
    assert first == again


@pytest.mark.memory_only
def test_plan_balances_by_weight():
    nodeids = _suite(40, 2)
    files = {f"tests/test_f{i:02d}.py": 10.0 + i for i in range(40)}
    plan = st.build_plan(nodeids, _weights(files=files), 6)
    average = sum(files.values()) / 6
    assert max(plan.planned_s) <= average + max(files.values())
    assert sum(plan.planned_s) == pytest.approx(sum(files.values()))


@pytest.mark.memory_only
def test_plan_keeps_a_file_together_unless_it_exceeds_one_shard():
    nodeids = _suite(12, 6)
    files = {f"tests/test_f{i:02d}.py": 60.0 for i in range(12)}
    plan = st.build_plan(nodeids, _weights(files=files), 4)
    for index in range(12):
        owners = {i for i, shard in enumerate(plan.shards) if any(n.startswith(f"tests/test_f{index:02d}.py::") for n in shard)}
        assert len(owners) == 1


@pytest.mark.memory_only
def test_plan_splits_an_oversized_file_only_between_classes_and_functions():
    """單檔超過一批的平均負載才拆；同一類別（class 級 fixture）與同一函式的全部參數不拆開。"""
    big = "tests/test_big.py"
    nodeids = (
        [f"{big}::TestOne::test_{i}" for i in range(5)]
        + [f"{big}::test_matrix[{i}]" for i in range(40)]
        + [f"{big}::TestTwo::test_{i}[p::{i}]" for i in range(5)]
        + [f"{big}::test_single_{i}" for i in range(10)]
        + _suite(4, 2)
    )
    units = {f"{big}::TestOne": 300.0, f"{big}::test_matrix": 500.0, f"{big}::TestTwo": 200.0}
    plan = st.build_plan(nodeids, _weights(files={big: 1100.0}, units=units), 3)
    owners: dict[str, set[int]] = {}
    for index, shard in enumerate(plan.shards):
        for nodeid in shard:
            owners.setdefault(st.nodeid_unit(nodeid), set()).add(index)
    assert all(len(v) == 1 for v in owners.values()), owners
    assert len({next(iter(v)) for unit, v in owners.items() if unit.startswith(big)}) > 1, "超過單批上限的檔案必須拆開"
    assert Counter(n for shard in plan.shards for n in shard) == Counter(nodeids)


@pytest.mark.memory_only
def test_oversized_file_is_cut_into_the_fewest_contiguous_pieces():
    """拆檔時依收集順序切成連續幾段（相鄰測試留在一起），段數取每段不超過上限的最小值；單元本身超過上限時不再切。"""
    units = {f"u{i:02d}": 10.0 for i in range(30)}
    pieces = st.split_units(units, 100.0)
    assert [name for names, _load in pieces for name in names] == list(units)
    assert [load for _names, load in pieces] == [100.0, 100.0, 100.0]
    lumpy = {"a": 90.0, "b": 5.0, "c": 250.0, "d": 40.0, "e": 40.0}
    pieces = st.split_units(lumpy, 100.0)
    assert [name for names, _load in pieces for name in names] == list(lumpy)
    assert sum(load for _names, load in pieces) == pytest.approx(sum(lumpy.values()))
    assert ["c"] in [names for names, _load in pieces]


@pytest.mark.memory_only
def test_plan_gives_unlisted_tests_a_default_weight_and_still_assigns_them():
    nodeids = _suite(3, 2) + [f"tests/test_new.py::test_{i}" for i in range(50)]
    plan = st.build_plan(nodeids, _weights(default=2.0, files={"tests/test_f00.py": 10.0}), 2)
    assert Counter(n for shard in plan.shards for n in shard) == Counter(nodeids)
    assert sum(plan.planned_s) == pytest.approx(10.0 + 2 * 2 * 2.0 + 50 * 2.0)


@pytest.mark.memory_only
def test_plan_survives_an_outdated_weight_file():
    """權重檔過期：檔案已刪、已改名、單元名稱改變、權重為 0，都不得漏分或產生空批。"""
    nodeids = _suite(6, 3)
    weights = _weights(
        files={"tests/test_gone.py": 9000.0, "tests/test_f00.py": 0.0, "tests/test_f01.py": 500.0},
        units={"tests/test_f01.py::test_removed": 400.0, "tests/test_gone.py::test_x": 1.0},
    )
    plan = st.build_plan(nodeids, weights, 4)
    assert Counter(n for shard in plan.shards for n in shard) == Counter(nodeids)
    assert all(plan.shards)
    assert st.stale_weight_files(nodeids, weights) == ["tests/test_gone.py"]


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("nodeids", "shards", "message"),
    [
        ([], 2, "沒有"),
        (["tests/test_a.py::test_x", "tests/test_a.py::test_x"], 1, "重複"),
        (["tests/test_a.py::test_x"], 2, "空批"),
        (["tests/test_a.py::test_x"], 0, "批數"),
    ],
    ids=["empty", "duplicate", "more-shards-than-units", "zero-shards"],
)
def test_plan_rejects_inputs_that_cannot_give_full_coverage(nodeids, shards, message):
    with pytest.raises(st.ShardError, match=message):
        st.build_plan(nodeids, _weights(), shards)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "payload",
    [
        "not json",
        "[]",
        '{"schema": "other", "environments": {}}',
        '{"schema": "ci-test-weights.v1", "environments": {}}',
        '{"schema": "ci-test-weights.v1", "environments": {"linux": {"default_test_s": 0, "files": {}, "units": {}}}}',
        '{"schema": "ci-test-weights.v1", "environments": {"linux": {"default_test_s": 1, "files": {"a": -1}, "units": {}}}}',
        '{"schema": "ci-test-weights.v1", "environments": {"linux": {"default_test_s": 1, "files": {"a": "x"}, "units": {}}}}',
        '{"schema": "ci-test-weights.v1", "environments": {"linux": {"default_test_s": 1, "files": {"a": NaN}, "units": {}}}}',
    ],
    ids=["bad-json", "not-object", "schema", "missing-env", "zero-default", "negative", "not-number", "nan"],
)
def test_weight_file_is_validated(tmp_path, payload):
    path = tmp_path / "w.json"
    path.write_text(payload, encoding="utf-8")
    with pytest.raises(st.ShardError):
        st.load_weights(path, "linux")


# ---------------------------------------------------------------- 3. 匯總核對（合成報告）


SUITE = _suite(9, 4) + TRICKY
EXCLUDED = ["tests/test_f00.py::test_excluded"]


def _junit(rows: list[dict]) -> bytes:
    suite = ET.Element("testsuite", name="pytest", errors="0", failures="0", skipped="0", tests=str(len(rows)), time="1.5")
    for row in rows:
        classname, name = st.junit_key(row["nodeid"])
        case = ET.SubElement(suite, "testcase", classname=classname, name=name, time="0.1")
        if row["outcome"] == "failed":
            ET.SubElement(case, "failure", message="x")
        elif row["outcome"] == "skipped":
            ET.SubElement(case, "skipped", message="x")
    root = ET.Element("testsuites")
    root.append(suite)
    return ET.tostring(root, encoding="utf-8")


def _shard_docs(shards: int = 3, suite: list[str] | None = None) -> list[dict]:
    suite = SUITE if suite is None else suite
    plan = st.build_plan(suite, _weights(), shards)
    return [
        {
            "schema": "ci-shard-report.v1",
            "env": "linux",
            "scope": "all",
            "index": index,
            "count": shards,
            "commit": COMMIT,
            "re2_installed": False,
            "finished": True,
            "exit_status": 0,
            "collect_errors": [],
            "excluded": list(EXCLUDED),
            "full": list(suite),
            "selected": list(suite),
            "assigned": list(mine),
            "results": [{"nodeid": n, "outcome": "passed", "duration": 0.1} for n in mine],
            "re2_touched": [],
        }
        for index, mine in enumerate(plan.shards, start=1)
    ]


def _write(tmp_path: Path, docs: list[dict | None], *, junit_docs: list[dict | None] | None = None) -> Path:
    base = tmp_path / "shards"
    base.mkdir(parents=True, exist_ok=True)
    for index, doc in enumerate(docs, start=1):
        if doc is None:
            continue
        target = base / f"linux-shard-{index}"
        target.mkdir()
        (target / "shard.json").write_text(json.dumps(doc), encoding="utf-8")
        source = junit_docs[index - 1] if junit_docs is not None else doc
        if source is not None:
            (target / "junit.xml").write_bytes(_junit(source["results"]))
    return base


def _expect(**changes) -> st.Expectation:
    values = {
        "env": "linux", "scope": "all", "shards": 3, "needs_result": "success", "commit": COMMIT,
        "weights": _weights(), "re2_installed": False, "excluded": tuple(EXCLUDED), "re2_files": None,
    }
    values.update(changes)
    return st.Expectation(**values)


def _problems(tmp_path: Path, docs, *, junit_docs=None, **changes) -> list[str]:
    return st.verify(st.load_shard_inputs(_write(tmp_path, docs, junit_docs=junit_docs)), _expect(**changes)).problems


@pytest.mark.memory_only
def test_verify_accepts_complete_shards(tmp_path):
    outcome = st.verify(st.load_shard_inputs(_write(tmp_path, _shard_docs())), _expect())
    assert outcome.problems == []
    assert outcome.collected == outcome.executed == len(SUITE)
    assert outcome.duplicates == 0


def _rerun_elsewhere(docs):
    docs[1]["results"].append(copy.deepcopy(docs[0]["results"][0]))


def _run_twice(docs):
    docs[0]["results"].append(copy.deepcopy(docs[0]["results"][0]))


def _not_executed(docs):
    docs[1]["results"].pop()


def _assigned_and_results_dropped(docs):
    """某批自己少分一支、也少跑一支：該批自洽，只有與重算的分批比對抓得到。"""
    docs[2]["assigned"].pop()
    docs[2]["results"].pop()


def _collected_less(docs):
    dropped = docs[1]["assigned"][0]
    for key in ("full", "selected"):
        docs[0][key].remove(dropped)


def _all_collected_less_than_assigned(docs):
    dropped = docs[1]["assigned"][0]
    for doc in docs:
        for key in ("full", "selected"):
            doc[key].remove(dropped)


def _selected_differs_from_full(docs):
    for doc in docs:
        doc["selected"].pop()


def _empty_shard(docs):
    docs[2]["assigned"] = []
    docs[2]["results"] = []


def _failed_test(docs):
    docs[0]["results"][0]["outcome"] = "failed"
    docs[0]["exit_status"] = 1


def _exit_status_only(docs):
    """全部測試通過但 session 以非零結束（例如 live guard）。"""
    docs[0]["exit_status"] = 1


def _collect_error(docs):
    docs[0]["collect_errors"] = [{"nodeid": "tests/test_bad.py", "message": "ImportError"}]


def _not_finished(docs):
    docs[0]["finished"] = False


def _other_commit(docs):
    docs[1]["commit"] = "b" * 40


def _other_count(docs):
    docs[1]["count"] = 4


def _duplicate_index(docs):
    docs[1]["index"] = 1


def _other_env(docs):
    docs[1]["env"] = "windows"


def _other_scope(docs):
    docs[1]["scope"] = "re2"


def _extra_exclusion(docs):
    for doc in docs:
        doc["excluded"].append("tests/test_f01.py::test_hidden")


def _exclusion_missing(docs):
    for doc in docs:
        doc["excluded"].clear()


def _exclusion_differs_between_shards(docs):
    docs[2]["excluded"] = []


def _re2_present(docs):
    docs[0]["re2_installed"] = True


def _duplicate_in_collection(docs):
    for doc in docs:
        doc["full"].append(doc["full"][0])
        doc["selected"].append(doc["selected"][0])


def _bad_schema(docs):
    docs[0]["schema"] = "ci-shard-report.v0"


def _missing_field(docs):
    del docs[0]["assigned"]


VERIFY_MUTATIONS = [
    _rerun_elsewhere, _run_twice, _not_executed, _assigned_and_results_dropped, _collected_less,
    _all_collected_less_than_assigned, _selected_differs_from_full, _empty_shard, _failed_test, _exit_status_only,
    _collect_error, _not_finished, _other_commit, _other_count, _duplicate_index, _other_env, _other_scope,
    _extra_exclusion, _exclusion_missing, _exclusion_differs_between_shards, _re2_present, _duplicate_in_collection,
    _bad_schema, _missing_field,
]


@pytest.mark.memory_only
@pytest.mark.parametrize("mutation", VERIFY_MUTATIONS, ids=lambda fn: fn.__name__.strip("_"))
def test_verify_rejects_mutation(tmp_path, mutation):
    docs = _shard_docs()
    before = copy.deepcopy(docs)
    mutation(docs)
    assert docs != before
    assert _problems(tmp_path, docs)


@pytest.mark.memory_only
@pytest.mark.parametrize("missing", [0, 1, 2])
def test_verify_rejects_a_shard_without_report(tmp_path, missing):
    docs: list[dict | None] = list(_shard_docs())
    docs[missing] = None
    problems = _problems(tmp_path, docs)
    assert any(f"第 {missing + 1} 批" in p and "報告" in p for p in problems), problems


@pytest.mark.memory_only
def test_verify_rejects_when_no_artifact_was_downloaded(tmp_path):
    result = st.verify(st.load_shard_inputs(tmp_path / "does-not-exist"), _expect())
    assert len([p for p in result.problems if "報告" in p]) == 3


@pytest.mark.memory_only
@pytest.mark.parametrize("result", ["failure", "cancelled", "skipped", ""])
def test_verify_rejects_unsuccessful_shard_job_result(tmp_path, result):
    """報告看似齊全，但分批 job 的結果不是 success（失敗、取消、略過）時仍不得通過。"""
    assert any("success" in p for p in _problems(tmp_path, _shard_docs(), needs_result=result))


@pytest.mark.memory_only
def test_verify_can_forbid_runtime_skips(tmp_path):
    """黑箱匯總不接受執行時的 skip：不執行的測試只能由清單列出。其他環境（預設）照舊接受。"""
    docs = _shard_docs()
    docs[1]["results"][0]["outcome"] = "skipped"
    assert _problems(tmp_path / "allowed", docs) == []
    problems = _problems(tmp_path / "forbidden", docs, forbid_skips=True)
    assert len(problems) == 1 and docs[1]["results"][0]["nodeid"] in problems[0]
    assert _problems(tmp_path / "clean", _shard_docs(), forbid_skips=True) == []


@pytest.mark.memory_only
@pytest.mark.parametrize("outcome", ["xfailed", "xpassed"])
def test_verify_can_forbid_expected_failures(tmp_path, outcome):
    """標成 xfail（含 `run=False` 根本不執行）同樣是不算數的測試：黑箱匯總只接受 passed。其他環境照舊接受。"""
    docs = _shard_docs()
    docs[1]["results"][0]["outcome"] = outcome
    assert _problems(tmp_path / "allowed", docs) == []
    problems = _problems(tmp_path / "forbidden", docs, forbid_skips=True)
    assert len(problems) == 1 and docs[1]["results"][0]["nodeid"] in problems[0] and outcome in problems[0]


@pytest.mark.memory_only
def test_verify_rejects_junit_missing_or_different(tmp_path):
    """junit 由 pytest 本身寫出，與外掛記錄的執行結果互為獨立來源，兩者必須逐支相同。"""
    docs = _shard_docs()
    assert any("junit" in p for p in _problems(tmp_path / "missing", docs, junit_docs=[docs[0], None, docs[2]]))
    fewer = copy.deepcopy(docs)
    fewer[1]["results"].pop()
    assert any("junit" in p for p in _problems(tmp_path / "fewer", docs, junit_docs=fewer))
    more = copy.deepcopy(docs)
    more[1]["results"].append(copy.deepcopy(more[1]["results"][0]))
    assert any("junit" in p for p in _problems(tmp_path / "more", docs, junit_docs=more))
    failed = copy.deepcopy(docs)
    failed[1]["results"][0]["outcome"] = "failed"
    assert any("junit" in p for p in _problems(tmp_path / "failed", docs, junit_docs=failed))


@pytest.mark.memory_only
def test_verify_rejects_junit_collection_failure_but_accepts_module_level_skip(tmp_path):
    base = _write(tmp_path, _shard_docs())
    junit = base / "linux-shard-1" / "junit.xml"
    tree = ET.fromstring(junit.read_bytes())
    case = ET.SubElement(tree[0], "testcase", classname="", name="tests.test_opt", time="0")
    mark = ET.SubElement(case, "skipped", message="collection skipped")
    junit.write_bytes(ET.tostring(tree))
    assert st.verify(st.load_shard_inputs(base), _expect()).problems == []
    mark.tag = "error"
    junit.write_bytes(ET.tostring(tree))
    assert st.verify(st.load_shard_inputs(base), _expect()).problems


@pytest.mark.memory_only
def test_verify_rejects_a_plan_made_with_other_weights(tmp_path):
    """分批依當下 checkout 的權重檔重算；各批若用了別的權重，分配不一致必須被指出，不得只看總數。"""
    skewed = _weights(files={"tests/test_f00.py": 500.0, "tests/test_f03.py": 400.0})
    assert any("重算" in p for p in _problems(tmp_path, _shard_docs(), weights=skewed))


@pytest.mark.memory_only
def test_verify_re2_scope_runs_exactly_the_related_files(tmp_path):
    files = {"tests/test_f01.py", "tests/test_f05.py", "tests/test_not_collected_here.py"}
    chosen = [n for n in SUITE if st.nodeid_file(n) in files]
    (doc,) = _shard_docs(1, chosen)
    doc.update(scope="re2", full=list(SUITE), re2_installed=True)
    expect = {"scope": "re2", "shards": 1, "re2_installed": True, "re2_files": frozenset(files)}
    assert _problems(tmp_path / "ok", [doc], **expect) == []
    fewer = copy.deepcopy(doc)
    for key in ("selected", "assigned", "results"):
        fewer[key].pop()
    assert _problems(tmp_path / "fewer", [fewer], **expect)
    absent = {**copy.deepcopy(doc), "re2_installed": False}
    assert any("re2" in p for p in _problems(tmp_path / "absent", [absent], **expect))


@pytest.mark.memory_only
def test_verify_re2_shards_together_run_every_related_test_exactly_once(tmp_path):
    """re2 輪分 2 批：合起來必須恰好各執行一次，少一批、漏跑、重複、挑錯範圍或 job 沒有成功都不得通過。"""
    files = frozenset({"tests/test_f01.py", "tests/test_f05.py", "tests/test_f07.py"})
    chosen = [n for n in SUITE if st.nodeid_file(n) in files]

    def shards(selected=chosen, count=2):
        docs = _shard_docs(count, selected)
        for doc in docs:
            doc.update(scope="re2", full=list(SUITE), re2_installed=True)
        return docs

    expect = {"scope": "re2", "shards": 2, "re2_installed": True, "re2_files": files}
    docs = shards()
    assert all(doc["results"] for doc in docs), "兩批都要有測試，否則下面的破壞驗不到東西"
    outcome = st.verify(st.load_shard_inputs(_write(tmp_path / "ok", docs)), _expect(**expect))
    assert outcome.problems == []
    assert outcome.collected == outcome.executed == len(chosen) and outcome.duplicates == 0

    assert any("第 2 批沒有上傳報告" in p for p in _problems(tmp_path / "missing", [docs[0], None], **expect))
    assert any("第 1 批沒有上傳報告" in p for p in _problems(tmp_path / "missing-first", [None, docs[1]], **expect))
    # 兩批都跑同一段：另一段沒有人執行。
    assert _problems(tmp_path / "same-part", [docs[0], copy.deepcopy(docs[0])], **expect)
    dropped = shards()
    dropped[1]["results"].pop()
    assert any("沒有任何一批執行" in p for p in _problems(tmp_path / "dropped", dropped, **expect))
    repeated = shards()
    repeated[1]["results"].append(copy.deepcopy(repeated[0]["results"][0]))
    assert any("執行超過一次" in p for p in _problems(tmp_path / "repeated", repeated, **expect))
    # 兩批都少選同一個相關檔：各批自己前後一致，只有與範圍比對才看得出來。
    narrowed = shards([n for n in chosen if st.nodeid_file(n) != "tests/test_f05.py"])
    assert _problems(tmp_path / "narrowed", narrowed, **expect)
    # 只有一批裝了 re2。
    absent = shards()
    absent[1]["re2_installed"] = False
    assert any("re2" in p for p in _problems(tmp_path / "absent", absent, **expect))
    # 批數改了但匯總沒跟著改。
    assert _problems(tmp_path / "three", shards(count=3), **expect)
    for result in ("failure", "cancelled", "skipped"):
        assert _problems(tmp_path / result, docs, needs_result=result, **expect)


@pytest.mark.memory_only
def test_verify_rejects_tests_that_touch_re2_outside_the_related_files(tmp_path):
    """re2 輪只跑相關測試檔；無 re2 輪在行程內實測「誰走到 re2 接縫」，名單外的檔案碰到就必須失敗。"""
    docs = _shard_docs()
    related = frozenset({"tests/test_f00.py"})
    docs[0]["re2_touched"] = ["tests/test_f00.py::test_0"]
    assert _problems(tmp_path / "ok", docs, re2_files=related) == []
    docs[1]["re2_touched"] = ["tests/test_f04.py::test_1"]
    assert any("tests/test_f04.py" in p for p in _problems(tmp_path / "outside", docs, re2_files=related))
    for doc in docs:
        doc["re2_touched"] = []
    assert any("實測" in p for p in _problems(tmp_path / "blind", docs, re2_files=related)), "一筆都沒量到代表偵測失效，不得當成通過"


# ---------------------------------------------------------------- 4. 合併產物與權重更新


def _resource(doc: dict, *, head: str = COMMIT, clean: bool = True) -> dict:
    count = len(doc["results"])
    zero = {"passed": 0, "failed": 0, "skipped": 0}
    return {
        "schema_version": 2, "format": "l1-results.v1", "runner": "pytest", "platform": "windows",
        "argv": ["pytest", "tests", "--ci-shard", f"{doc['index']}/3"], "markexpr": "core_portable or windows_native",
        "counts": {"core_portable": {"passed": count, "failed": 0, "skipped": 0}, "posix_only": dict(zero)},
        "resources": {"memory_only": {"passed": count, "failed": 0, "skipped": 0}},
        "not_collected_platform": ["tests/test_posix.py"], "core_portable_platform_skips": [],
        "collected": list(doc["assigned"]),
        "deselected": EXCLUDED + [n for n in doc["selected"] if n not in doc["assigned"]],
        "results": [{"nodeid": r["nodeid"], "outcome": "passed", "skip_kind": None,
                     "phases": {"setup": "passed", "call": "passed", "teardown": "passed"}} for r in doc["results"]],
        "exit_code": 0, "finished": True, "deployed_content": None, "uart_kind": "native",
        "provenance": {"schema": "pytest-l1-provenance.v1", "platform": "windows",
                       "git": {"head": head, "clean": clean, "end": {"head": head, "clean": clean}}},
    }


@pytest.mark.memory_only
def test_merged_windows_artifacts_equal_one_full_run(tmp_path):
    """既有 artifact l1-windows 的兩個檔（junit、資源報告）合併後內容等於整套跑一次：每支一列、依收集順序。"""
    import jsonschema

    docs = _shard_docs()
    base = _write(tmp_path, docs)
    for doc in docs:
        (base / f"linux-shard-{doc['index']}" / "resource-report-windows.json").write_text(
            json.dumps(_resource(doc)), encoding="utf-8")
    # 每一批都收集整套，所以模組層 importorskip 的收集紀錄每批各一列；整套跑一次只有一列。
    for doc in docs:
        junit = base / f"linux-shard-{doc['index']}" / "junit.xml"
        tree = ET.fromstring(junit.read_bytes())
        tree[0].set("tests", str(len(doc["results"]) + 1))
        tree[0].set("skipped", "1")
        ET.SubElement(ET.SubElement(tree[0], "testcase", classname="", name="tests.test_opt", time="0"), "skipped", message="collection skipped")
        junit.write_bytes(ET.tostring(tree))
    inputs = st.load_shard_inputs(base)
    st.write_merged_junit(inputs, tmp_path / "junit-windows.xml")
    st.write_merged_resource_report(inputs, tmp_path / "resource-report-windows.json")

    suite = ET.parse(tmp_path / "junit-windows.xml").getroot()[0]
    cases = [(c.get("classname"), c.get("name")) for c in suite.iter("testcase")]
    assert cases == [*(st.junit_key(n) for n in SUITE), ("", "tests.test_opt")]
    assert (suite.get("tests"), suite.get("skipped")) == (str(len(SUITE) + 1), "1")

    merged = json.loads((tmp_path / "resource-report-windows.json").read_text(encoding="utf-8"))
    assert merged["collected"] == SUITE
    assert [r["nodeid"] for r in merged["results"]] == SUITE
    assert merged["deselected"] == EXCLUDED
    assert merged["counts"]["core_portable"]["passed"] == len(SUITE)
    assert merged["not_collected_platform"] == ["tests/test_posix.py"]
    assert merged["exit_code"] == 0 and merged["finished"] is True and merged["merged_shards"] == 3
    schema = json.loads((ROOT / "tests/acceptance/l1_results.schema.json").read_text(encoding="utf-8"))
    jsonschema.Draft202012Validator(schema).validate(merged)


@pytest.mark.memory_only
def test_merged_resource_report_keeps_failure_and_dirty_provenance(tmp_path):
    docs = _shard_docs()
    base = _write(tmp_path, docs)
    for doc in docs:
        report = _resource(doc, clean=doc["index"] != 2)
        report["exit_code"] = 1 if doc["index"] == 3 else 0
        (base / f"linux-shard-{doc['index']}" / "resource-report-windows.json").write_text(
            json.dumps(report), encoding="utf-8")
    st.write_merged_resource_report(st.load_shard_inputs(base), tmp_path / "r.json")
    merged = json.loads((tmp_path / "r.json").read_text(encoding="utf-8"))
    assert merged["exit_code"] == 1
    assert merged["provenance"]["git"]["clean"] is False


@pytest.mark.memory_only
def test_merge_rejects_missing_shard_files(tmp_path):
    base = _write(tmp_path, _shard_docs())
    inputs = st.load_shard_inputs(base)
    with pytest.raises(st.ShardError):
        st.write_merged_resource_report(inputs, tmp_path / "r.json")


@pytest.mark.memory_only
def test_weights_are_regenerated_from_shard_reports(tmp_path):
    """多次執行逐檔取最慢的一次；其他環境的權重不動；只有大檔記到函式層級；只在部分執行出現的新測試照樣計入。"""
    def run(name: str, big: float, extra: list[str]) -> Path:
        docs = _shard_docs(suite=SUITE + extra)
        for doc in docs:
            for row in doc["results"]:
                row["duration"] = big if row["nodeid"].startswith("tests/test_f03.py") else 0.5
        return _write(tmp_path / name, docs)

    first, second = run("first", 100.0, []), run("second", 140.0, ["tests/test_new.py::test_x"])
    out = tmp_path / "w.json"
    out.write_text(json.dumps({"schema": "ci-test-weights.v1", "environments": {
        "windows": {"source": "keep", "default_test_s": 3.0, "files": {"tests/x.py": 1.0}, "units": {}}}}), encoding="utf-8")
    st.update_weights(out, "linux", [st.load_shard_inputs(first), st.load_shard_inputs(second)], source="測試", unit_detail_s=300.0)
    weights = st.load_weights(out, "linux")
    assert weights.files["tests/test_f03.py"] == pytest.approx(560.0)
    assert weights.files["tests/test_f00.py"] == pytest.approx(2.0)
    assert weights.files["tests/test_new.py"] == pytest.approx(0.5)
    assert weights.units == {f"tests/test_f03.py::test_{i}": 140.0 for i in range(4)}
    assert st.load_weights(out, "windows").files == {"tests/x.py": 1.0}


# ---------------------------------------------------------------- 5. 真 pytest：外掛 → 報告 → 核對


PROJECT = {
    "tests/test_alpha.py": '''
import pytest

@pytest.fixture(scope="module")
def shared():
    return []

@pytest.mark.parametrize("value", ["a::b", "x [y]", "C:\\\\dir", "中文"])
def test_param(shared, value):
    shared.append(value)

@pytest.mark.skip(reason="x")
def test_skipped():
    pass

@pytest.mark.xfail(reason="x")
def test_xfail():
    assert False
''',
    "tests/test_beta.py": '''
class TestGroup:
    def test_one(self):
        pass

    def test_two(self):
        pass

def test_excluded():
    raise AssertionError("不應執行")
''',
    "tests/test_gamma.py": "def test_a():\n    pass\n\ndef test_b():\n    pass\n",
}


def _project(tmp_path: Path, extra: dict[str, str] | None = None) -> Path:
    root = tmp_path / "proj"
    for name, text in {**PROJECT, **(extra or {})}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    (root / "pytest.ini").write_text("[pytest]\n", encoding="utf-8")
    weights = {"schema": "ci-test-weights.v1", "environments": {"linux": {
        "source": "x", "default_test_s": 1.0, "files": {"tests/test_alpha.py": 3.0, "tests/test_removed.py": 5.0}, "units": {}}}}
    (root / "w.json").write_text(json.dumps(weights), encoding="utf-8")
    return root


def _run_shard(root: Path, index: int, count: int, *more: str) -> subprocess.CompletedProcess:
    out = root / "out" / f"linux-shard-{index}"
    out.mkdir(parents=True, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTEST_", "SW_", "SERIALWRAP_"))}
    env.update(PYTHONPATH=str(ROOT), PYTHONUTF8="1")
    return subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/", "--deselect", "tests/test_beta.py::test_excluded",
         "-p", "scripts.ci.pytest_shard", "--ci-shard", f"{index}/{count}", "--ci-shard-env", "linux",
         "--ci-shard-weights", "w.json", "--ci-shard-out", str(out), f"--junitxml={out / 'junit.xml'}", *more],
        cwd=root, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300,
    )


def _verify_cli(root: Path, count: int, *more: str, excluded_args: list[str] | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(ROOT / "scripts/ci/shard_tests.py"), "verify", "--env", "linux", "--shards", str(count),
         "--needs-result", "success", "--reports", str(root / "out"), "--weights", str(root / "w.json"),
         "--expect-re2", "present" if _re2_present_here() else "absent",
         *(excluded_args or ["--expect-excluded", "tests/test_beta.py::test_excluded"]), *more],
        cwd=root, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300,
        env={**os.environ, "PYTHONUTF8": "1"},
    )


def _re2_present_here() -> bool:
    from importlib.util import find_spec

    return find_spec("re2") is not None


@pytest.mark.process_rpc
def test_real_pytest_shards_cover_the_suite_exactly_once(tmp_path):
    root = _project(tmp_path)
    for index in (1, 2, 3):
        run = _run_shard(root, index, 3)
        assert run.returncode == 0, run.stdout + run.stderr
    docs = [json.loads((root / "out" / f"linux-shard-{i}" / "shard.json").read_text(encoding="utf-8")) for i in (1, 2, 3)]
    assert docs[0]["full"] == docs[1]["full"] == docs[2]["full"]
    executed = Counter(r["nodeid"] for doc in docs for r in doc["results"])
    assert set(executed.values()) == {1} and len(executed) == 10
    assert Counter(r["outcome"] for doc in docs for r in doc["results"]) == {"passed": 8, "skipped": 1, "xfailed": 1}
    checked = _verify_cli(root, 3)
    assert checked.returncode == 0, checked.stdout + checked.stderr
    assert "收集 10 支、執行 10 支、重複 0 支" in checked.stdout
    # 同一批測試、不同批數的核對必須失敗（批數是核對條件，不是由報告自報）。
    assert _verify_cli(root, 4).returncode != 0


@pytest.mark.process_rpc
def test_real_pytest_failure_collection_error_and_crash_are_rejected(tmp_path):
    failing = _project(tmp_path / "fail", {"tests/test_zeta.py": "def test_bad():\n    assert False\n"})
    assert sorted(_run_shard(failing, i, 2).returncode for i in (1, 2)) == [0, 1]
    checked = _verify_cli(failing, 2)
    assert checked.returncode == 1 and "tests/test_zeta.py::test_bad" in checked.stdout

    broken = _project(tmp_path / "collect", {"tests/test_zeta.py": "import no_such_module_for_ci_shards\n"})
    for index in (1, 2):
        assert _run_shard(broken, index, 2).returncode == 2, "收集階段錯誤必須讓每一批都失敗"
    checked = _verify_cli(broken, 2)
    assert checked.returncode == 1 and "收集" in checked.stdout and "tests/test_zeta.py" in checked.stdout

    crashing = _project(tmp_path / "crash", {"tests/test_zeta.py": "import os\n\ndef test_crash():\n    os._exit(0)\n"})
    for index in (1, 2):
        _run_shard(crashing, index, 2)
    missing = [i for i in (1, 2) if not (crashing / "out" / f"linux-shard-{i}" / "shard.json").exists()]
    assert len(missing) == 1, "行程直接結束（即使結束碼為 0）不會留下報告"
    checked = _verify_cli(crashing, 2)
    assert checked.returncode == 1 and f"第 {missing[0]} 批" in checked.stdout


@pytest.mark.process_rpc
def test_real_pytest_rejects_unusable_shard_options(tmp_path):
    root = _project(tmp_path)
    assert _run_shard(root, 1, 40).returncode == 4, "批數多於可分配單位會出現空批，必須直接拒絕"
    assert _run_shard(root, 3, 2).returncode == 4
    stale = root / "out" / "linux-shard-1" / "shard.json"
    stale.write_text("{}", encoding="utf-8")
    assert _run_shard(root, 1, 40).returncode == 4
    assert not stale.exists(), "被拒絕的執行不得留下上一輪的報告冒充結果"


# ---------------------------------------------------------------- 6. 不執行的測試清單


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "payload",
    [
        "not json",
        "[]",
        '{"schema": "other", "tests": {}}',
        '{"schema": "ci-exclusions.v1", "tests": ["tests/a.py::x"]}',
        '{"schema": "ci-exclusions.v1", "tests": {"tests/a.py::x": " "}}',
        '{"schema": "ci-exclusions.v1", "tests": {"tests/a.py::x": null}}',
        '{"schema": "ci-exclusions.v1", "tests": {"tests/a.py::x": "甲", "tests/a.py::x": "乙"}}',
        '{"schema": "ci-exclusions.v1", "tests": {"tests/b.py::x": "甲", "tests/a.py::x": "乙"}}',
    ],
    ids=["bad-json", "not-object", "schema", "not-mapping", "blank-reason", "no-reason", "duplicate", "unsorted"],
)
def test_exclusion_list_is_validated(tmp_path, payload):
    path = tmp_path / "list.json"
    path.write_text(payload, encoding="utf-8")
    with pytest.raises(exclusions.ExclusionError):
        exclusions.load(path)


@pytest.mark.process_rpc
def test_verify_cli_compares_the_exclusion_list_exactly(tmp_path):
    """清單多一支或少一支都失敗；清單本身不合格式也失敗。"""
    root = _project(tmp_path)
    for index in (1, 2):
        assert _run_shard(root, index, 2).returncode == 0
    path = root / "excluded.json"

    def check(tests: dict[str, str]) -> subprocess.CompletedProcess:
        path.write_text(json.dumps({"schema": "ci-exclusions.v1", "tests": tests}), encoding="utf-8")
        return _verify_cli(root, 2, excluded_args=["--expect-excluded-file", str(path)])

    exact = {"tests/test_beta.py::test_excluded": "示範"}
    assert check(exact).returncode == 0
    missing = check({})
    assert missing.returncode == 1 and "tests/test_beta.py::test_excluded" in missing.stdout
    extra = check({**exact, "tests/test_gamma.py::test_a": "其實有執行"})
    assert extra.returncode == 1 and "tests/test_gamma.py::test_a" in extra.stdout
    assert check({"tests/test_beta.py::test_excluded": ""}).returncode == 1


# ---------------------------------------------------------------- 7. 提交的權重檔與 workflow 批數


SHARD_JOBS = {
    "linux": ("tests.yml", "pytest-shard"), "windows": ("tests.yml", "pytest-windows-shard"), "rust-blackbox": ("rust.yml", "rust-linux-blackbox"),
    "linux-re2": ("tests.yml", "pytest-re2-shard"),
}
SHARD_LIMIT_S = 35 * 60


@pytest.mark.memory_only
@pytest.mark.parametrize("env", sorted(SHARD_JOBS))
def test_committed_weights_keep_every_shard_under_the_limit(env):
    """以提交的權重與 workflow 的批數分批，每批預估執行時間不超過 35 分鐘。"""
    weights = st.load_weights(WEIGHTS_JSON, env)
    detailed = {st.nodeid_file(unit) for unit in weights.units}
    assert detailed <= set(weights.files)
    nodeids = [f"{f}::test_x" for f in weights.files] + list(weights.units)
    name, job = SHARD_JOBS[env]
    workflow = yaml.safe_load((ROOT / ".github/workflows" / name).read_text(encoding="utf-8"))
    shards = workflow["jobs"][job]["strategy"]["matrix"]["shard"]
    plan = st.build_plan(nodeids, weights, len(shards))
    assert max(plan.planned_s) <= SHARD_LIMIT_S, [round(s) for s in plan.planned_s]


@pytest.mark.memory_only
def test_committed_weight_files_are_mostly_current():
    """權重檔過期只影響平衡、不影響涵蓋；大半條目已不存在時才要求重產。"""
    for env in SHARD_JOBS:
        weights = st.load_weights(WEIGHTS_JSON, env)
        gone = [f for f in weights.files if not (ROOT / f).is_file()]
        assert len(gone) * 4 <= len(weights.files), f"{env} 權重檔有 {len(gone)} 個檔案已不存在，請依 shard_tests.py 的說明重產"
        assert all(re.fullmatch(r"tests/[^\\]+\.py", f) for f in weights.files)


# ---------------------------------------------------------------- 8. G6：--forbid-skips 涵蓋收集階段整檔跳過


@pytest.mark.process_rpc
def test_g6_forbid_skips_rejects_unlisted_module_importorskip_and_preserves_normal_policy(tmp_path):
    """G6(a)(c)：模組層 importorskip 在 --forbid-skips 下必須失敗並寫出模組與原因；一般批次（無 --forbid-skips）照常通過。"""
    root = _project(
        tmp_path,
        {
            "tests/test_alpha.py": "def test_ok():\n    assert True\n",
            "tests/test_opt_dep.py": (
                "import pytest\n"
                "pytest.importorskip('no_such_dep_for_g6_test')\n"
                "def test_never_collected():\n"
                "    pass\n"
            ),
        },
    )
    for index in (1, 2):
        run = _run_shard(root, index, 2)
        assert run.returncode == 0, run.stdout + run.stderr

    # 報告必須記錄收集階段跳過的模組與原因。
    doc = json.loads((root / "out" / "linux-shard-1" / "shard.json").read_text(encoding="utf-8"))
    assert doc.get("collect_skips") == [
        {"nodeid": "tests/test_opt_dep.py", "reason": doc["collect_skips"][0]["reason"]}
    ]
    assert "no_such_dep_for_g6_test" in doc["collect_skips"][0]["reason"]

    # G6(a)：--forbid-skips 必須拒絕未列入排除清單的整檔跳過，並寫出模組與原因。
    strict = _verify_cli(root, 2, "--forbid-skips")
    assert strict.returncode == 1, strict.stdout + strict.stderr
    assert "tests/test_opt_dep.py" in strict.stdout and "no_such_dep_for_g6_test" in strict.stdout

    # G6(c)：一般 pytest 批次（不帶 --forbid-skips）政策不變，照常通過。
    normal = _verify_cli(root, 2)
    assert normal.returncode == 0, normal.stdout + normal.stderr


@pytest.mark.process_rpc
def test_g6_forbid_skips_allows_listed_module_and_rejects_item_or_stale_hiding(tmp_path):
    """G6(b)：已列入排除清單的模組級收集跳過可通過；只列測試項目或留過期模組項目皆不可藏匿跳過。"""
    root = _project(
        tmp_path,
        {
            "tests/test_alpha.py": "def test_ok():\n    assert True\n",
            "tests/test_opt_dep.py": (
                "import pytest\n"
                "pytest.importorskip('no_such_dep_for_g6_listed')\n"
                "def test_never_collected():\n"
                "    pass\n"
            ),
        },
    )
    for index in (1, 2):
        run = _run_shard(root, index, 2)
        assert run.returncode == 0, run.stdout + run.stderr

    excl_path = root / "excluded.json"

    def run_strict(entries: dict[str, str]) -> subprocess.CompletedProcess:
        excl_path.write_text(
            json.dumps({"schema": "ci-exclusions.v1", "tests": dict(sorted(entries.items()))}),
            encoding="utf-8",
        )
        return _verify_cli(root, 2, "--forbid-skips", excluded_args=["--expect-excluded-file", str(excl_path)])

    # G6(b)：明確將模組列入排除清單並附理由 -> 通過。
    listed_ok = run_strict({
        "tests/test_beta.py::test_excluded": "示範排除項目",
        "tests/test_opt_dep.py": "此環境刻意不裝選用依賴",
    })
    assert listed_ok.returncode == 0, listed_ok.stdout + listed_ok.stderr

    # 不可藉排除單一測試項目藏匿整檔跳過。
    item_only = run_strict({
        "tests/test_beta.py::test_excluded": "示範排除項目",
        "tests/test_opt_dep.py::test_never_collected": "只排除一支不代表整個模組可跳過",
    })
    assert item_only.returncode == 1 and "tests/test_opt_dep.py" in item_only.stdout

    # 不可預留未實際跳過的模組在排除清單內。
    stale_mod = run_strict({
        "tests/test_beta.py::test_excluded": "示範排除項目",
        "tests/test_opt_dep.py": "此環境刻意不裝選用依賴",
        "tests/test_gamma.py": "這個模組其實有跑，不應留在排除清單",
    })
    assert stale_mod.returncode == 1 and "tests/test_gamma.py" in stale_mod.stdout


@pytest.mark.memory_only
def test_g6_forbid_skips_rejects_junit_collection_skip_even_without_shard_field(tmp_path):
    """FR-proto-06 探針：即使 shard.json 未記 collect_skips，junit 出現 classname='' 的收集跳過在 forbid_skips=True 時也必須失敗。"""
    base = _write(tmp_path, _shard_docs())
    junit = base / "linux-shard-1" / "junit.xml"
    tree = ET.fromstring(junit.read_bytes())
    case = ET.SubElement(tree[0], "testcase", classname="", name="tests.test_opt_probe", time="0")
    skip_el = ET.SubElement(case, "skipped", message="collection skipped")
    skip_el.text = "missing optional dependency probe_xyz"
    junit.write_bytes(ET.tostring(tree))

    # G6(c)：一般批次仍允許。
    assert st.verify(st.load_shard_inputs(base), _expect(forbid_skips=False)).problems == []
    # G6(a)：forbid_skips=True 必須失敗並指出模組與原因。
    problems = st.verify(st.load_shard_inputs(base), _expect(forbid_skips=True)).problems
    assert problems, "forbid_skips=True 不得放行 junit 收集階段整檔跳過"
    joined = "\n".join(problems)
    assert "tests.test_opt_probe" in joined and "probe_xyz" in joined


@pytest.mark.memory_only
def test_g6_cross_shard_collect_skip_comparison_ignores_reason_text_and_is_strict_only(tmp_path):
    """G6（第 2 輪）：同一個模組在各批的跳過原因文字（依賴路徑等）不同不得誤紅；一般批次不比對收集階段跳過；
    嚴格模式只以模組集合比對各批，模組不同仍失敗。"""
    module = "tests/test_optional.py"
    docs = _shard_docs()
    for index, doc in enumerate(docs, start=1):
        doc["collect_skips"] = [{"nodeid": module, "reason": f"missing dep at /runner-{index}/site-packages"}]
    base = _write(tmp_path, docs)
    inputs = st.load_shard_inputs(base)

    # 一般批次（舊政策）：不因收集階段跳過的原因文字而失敗。
    assert st.verify(inputs, _expect(forbid_skips=False)).problems == []

    # 嚴格模式：模組列入排除清單後，各批原因文字不同仍通過。
    listed = _expect(forbid_skips=True, excluded=(*EXCLUDED, module))
    assert st.verify(st.load_shard_inputs(base), listed).problems == []

    # 嚴格模式：各批的模組集合不同必須失敗。
    docs2 = _shard_docs()
    docs2[0]["collect_skips"] = [{"nodeid": module, "reason": "x"}]
    for doc in docs2[1:]:
        doc["collect_skips"] = []
    problems = st.verify(
        st.load_shard_inputs(_write(tmp_path / "diff", docs2)),
        _expect(forbid_skips=True, excluded=(*EXCLUDED, module)),
    ).problems
    assert any("收集階段整檔跳過的模組不同" in p for p in problems), problems
