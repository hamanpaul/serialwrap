#!/usr/bin/env python3
"""CI 測試分批與涵蓋核對（只用標準函式庫；匯總 job 不必安裝 pytest）。

分工：

- 每一批都由 `scripts/ci/pytest_shard.py`（pytest 外掛）收集整套 `tests/`，以本模組的 `build_plan` 依提交的權重檔算出同一份分批，
  只執行自己那批，並把「收集到什麼、分到什麼、實際執行了什麼」寫成 `shard.json`；pytest 另寫 `junit.xml`。
- 匯總以 `verify` 核對全部報告：每支收集到的測試恰好執行一次。缺報告、空批、收集錯誤、收集數不同、漏跑、重複、失敗、取消
  都算失敗。核對逐支比對 nodeid，並以 pytest 自己寫的 junit 交叉核對，不靠數字相加。

用法：

  python3 scripts/ci/shard_tests.py verify --env linux --shards 9 --needs-result success --reports <目錄> ...
  # 依 CI 的實測耗時重產權重（先把各批 artifact 下載到 <目錄>/<artifact 名稱>/；一次 run 一個目錄，給多個時逐檔取最慢的一次）：
  python3 scripts/ci/shard_tests.py weights --env linux --reports <目錄>... --source "<run 編號或說明>"

re2 輪（`--scope re2`）用自己的環境 `linux-re2`，報告取自 `re2-shard-*`。
權重檔（`scripts/ci/test_weights.json`）過期只影響各批是否平均，不影響涵蓋：不在檔內的測試用預設權重照樣分到；已刪除的條目略過。
同一檔案原則上放同一批；只有單檔超過一批的平均負載時才依收集順序切成連續幾段，且只在頂層類別或函式之間切
（類別與同一函式的全部參數不拆開）。
模組級 fixture 在拆開後由每批各自建立，語意不變。
"""
from __future__ import annotations

import argparse
import importlib
import json
import math
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

WEIGHTS_SCHEMA = "ci-test-weights.v1"
REPORT_SCHEMA = "ci-shard-report.v1"
REPORT_NAME = "shard.json"
JUNIT_NAME = "junit.xml"
RESOURCE_REPORT_NAME = "resource-report-windows.json"
DEFAULT_WEIGHTS = Path(__file__).resolve().with_name("test_weights.json")
REPO = Path(__file__).resolve().parents[2]

# 執行時間過短的條目仍給一點份量，避免全部塞進同一批，也避免產生空批。
_MIN_TEST_S = 0.001
# 外掛記錄的合格結果；其餘（failed，或沒有任何階段回報結果）都算問題。
_GOOD_OUTCOMES = frozenset({"passed", "skipped", "xfailed", "xpassed"})
# 逐項列出的上限：避免整批缺席時把上千個 nodeid 印進 log。
_SHOW = 10


class ShardError(ValueError):
    """輸入無法保證完整涵蓋。"""


# ---------------------------------------------------------------- nodeid


def _split(nodeid: str) -> tuple[str, list[str], str]:
    """拆成（檔案、類別與函式名稱、參數段）。參數段含第一個 `[` 起的全部內容，其中的 `::`、`\\` 不解讀。"""
    head, bracket, params = nodeid.partition("[")
    file, *names = head.split("::")
    return file.replace("\\", "/"), names, bracket + params


def nodeid_file(nodeid: str) -> str:
    return _split(nodeid)[0]


def nodeid_unit(nodeid: str) -> str:
    """拆檔時的最小單位：頂層類別，或模組層函式（含全部參數）。"""
    file, names, _params = _split(nodeid)
    return "::".join([file, *names[:1]])


# junit 內以 `#xNN` 表示的字元。範圍刻意與 `_pytest.junitxml.bin_xml_escape` 相同（含它把 U+10000 以上也跳脫的行為），
# 才能逐支對上 pytest 寫出的名稱；tests/test_ci_shards.py 逐字對照。
_ILLEGAL_XML = re.compile("[^\u0009\u000a\u000d\u0020-\ud7ff\ue000-\ufffd]")


def _xml_escape(text: str) -> str:
    def repl(match: re.Match[str]) -> str:
        code = ord(match.group())
        return f"#x{code:02X}" if code <= 0xFF else f"#x{code:04X}"

    return _ILLEGAL_XML.sub(repl, text)


def junit_key(nodeid: str) -> tuple[str, str]:
    """nodeid 對應的 junit `(classname, name)`。"""
    file, names, params = _split(nodeid)
    parts = [re.sub(r"\.py$", "", file.replace("/", ".")), *names]
    parts[-1] += params
    return ".".join(parts[:-1]), _xml_escape(parts[-1])


def _junit_module_name(nodeid: str) -> str:
    """模組層收集跳過在 junit `<testcase classname="" name="...">` 中的名稱。"""
    file, names, params = _split(nodeid)
    parts = [re.sub(r"\.py$", "", file.replace("/", ".")), *names]
    if params:
        parts[-1] += params
    return ".".join(parts)


# ---------------------------------------------------------------- 權重與分批


@dataclass(frozen=True)
class Weights:
    default_test_s: float
    files: dict[str, float]
    units: dict[str, float]


@dataclass(frozen=True)
class Plan:
    shards: list[list[str]]
    planned_s: list[float]


def _read_json(path: Path) -> Any:
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise ShardError(f"無法讀取 {path}：{exc}") from exc


def _seconds(value: Any, where: str, *, positive: bool = False) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0 or (positive and value <= 0):
        raise ShardError(f"權重檔的 {where} 不是合法秒數：{value!r}")
    return float(value)


def load_weights(path: Path, env: str) -> Weights:
    payload = _read_json(path)
    if not isinstance(payload, dict) or payload.get("schema") != WEIGHTS_SCHEMA or not isinstance(payload.get("environments"), dict):
        raise ShardError(f"{path} 不是 {WEIGHTS_SCHEMA}")
    section = payload["environments"].get(env)
    if not isinstance(section, dict) or not isinstance(section.get("files"), dict) or not isinstance(section.get("units"), dict):
        raise ShardError(f"{path} 沒有環境 {env!r} 的權重")
    return Weights(
        default_test_s=_seconds(section.get("default_test_s"), "default_test_s", positive=True),
        files={name: _seconds(value, name) for name, value in section["files"].items()},
        units={name: _seconds(value, name) for name, value in section["units"].items()},
    )


def stale_weight_files(nodeids: Iterable[str], weights: Weights) -> list[str]:
    """權重檔裡已不存在於收集結果的檔案（只供提示）。"""
    return sorted(set(weights.files) - {nodeid_file(n) for n in nodeids})


def _unit_weights(file_weight: float, units: dict[str, int], weights: Weights) -> dict[str, float]:
    """把一個檔案拆成單元時各單元的權重：有實測用實測，沒有的依測試數分攤檔案剩餘的權重。"""
    known = {unit: weights.units[unit] for unit in units if unit in weights.units}
    unknown = {unit: count for unit, count in units.items() if unit not in known}
    rest = max(file_weight - sum(known.values()), 0.0)
    total = sum(unknown.values())
    return {**known, **{unit: max(rest * count / total, _MIN_TEST_S * count) for unit, count in unknown.items()}}


def split_units(units: dict[str, float], limit: float) -> list[tuple[list[str], float]]:
    """把一個檔案的單元依收集順序切成連續幾段：段數取「每段都不超過 limit」的最小值（切到每段一個單元為止）。"""
    total = sum(units.values())
    parts = max(2, math.ceil(total / limit))
    while True:
        parts = min(parts, len(units))
        chunks: list[tuple[list[str], float]] = []
        done, previous = 0.0, -1
        for unit, weight in units.items():
            # 以單元的中點落在哪一段決定歸屬，段落因此連續且大致等重。
            slot = parts if parts == len(units) else min(int((done + weight / 2) * parts / total), parts - 1)
            if slot != previous or parts == len(units):
                chunks.append(([], 0.0))
                previous = slot
            names, load = chunks[-1]
            names.append(unit)
            chunks[-1] = (names, load + weight)
            done += weight
        if parts == len(units) or max(load for _names, load in chunks) <= limit:
            return chunks
        parts += 1


def build_plan(nodeids: Sequence[str], weights: Weights, shards: int) -> Plan:
    """決定性分批：同一份 nodeid 清單與權重一定得到同一份結果；每支恰好分到一批，批內維持收集順序。"""
    if shards < 1:
        raise ShardError(f"批數必須 ≥ 1：{shards}")
    if not nodeids:
        raise ShardError("沒有收集到任何測試")
    repeated = [n for n, count in Counter(nodeids).items() if count > 1]
    if repeated:
        raise ShardError(f"收集結果有重複的 nodeid：{repeated[:_SHOW]}")

    files: dict[str, dict[str, int]] = {}
    for nodeid in nodeids:
        units = files.setdefault(nodeid_file(nodeid), {})
        unit = nodeid_unit(nodeid)
        units[unit] = units.get(unit, 0) + 1
    file_weights = {
        name: max(weights.files.get(name, weights.default_test_s * sum(units.values())), _MIN_TEST_S * sum(units.values()))
        for name, units in files.items()
    }
    average = sum(file_weights.values()) / shards

    # 分配單位：整個檔案，或超過一批平均負載的檔案切出的一段。鍵取檔案或該段第一個單元，供同重時排序。
    atoms: dict[str, float] = {}
    members: dict[str, str] = {}
    for name, units in files.items():
        if file_weights[name] > average and len(units) > 1:
            weighed = _unit_weights(file_weights[name], units, weights)
            for names, load in split_units({unit: weighed[unit] for unit in units}, average):
                atoms[names[0]] = load
                members.update(dict.fromkeys(names, names[0]))
        else:
            atoms[name] = file_weights[name]
            members.update(dict.fromkeys(units, name))
    if len(atoms) < shards:
        raise ShardError(f"可分配的單位只有 {len(atoms)} 個，分成 {shards} 批會出現空批")

    # 由重到輕依序放進目前最輕的一批；同重時以名稱與批號決定，不受輸入順序影響。
    loads = [0.0] * shards
    owner: dict[str, int] = {}
    for name, weight in sorted(atoms.items(), key=lambda item: (-item[1], item[0])):
        index = min(range(shards), key=lambda i: (loads[i], i))
        owner[name] = index
        loads[index] += weight

    result: list[list[str]] = [[] for _ in range(shards)]
    for nodeid in nodeids:
        result[owner[members[nodeid_unit(nodeid)]]].append(nodeid)
    return Plan(shards=result, planned_s=loads)


# ---------------------------------------------------------------- 讀取各批報告


@dataclass(frozen=True)
class ShardInput:
    name: str
    directory: Path
    report: dict[str, Any] | None
    junit: ET.Element | None
    errors: tuple[str, ...] = ()

    @property
    def index(self) -> int:
        value = self.report.get("index") if self.report else None
        return value if isinstance(value, int) else 0


_REPORT_FIELDS: dict[str, type | tuple[type, ...]] = {
    "env": str, "scope": str, "index": int, "count": int, "re2_installed": bool, "finished": bool, "exit_status": int,
    "collect_errors": list, "excluded": list, "full": list, "selected": list, "assigned": list, "results": list, "re2_touched": list,
}


def _valid_report(report: Any) -> str | None:
    if not isinstance(report, dict) or report.get("schema") != REPORT_SCHEMA:
        return f"schema 不是 {REPORT_SCHEMA}"
    for name, kind in _REPORT_FIELDS.items():
        if not isinstance(report.get(name), kind) or (kind is int and isinstance(report.get(name), bool)):
            return f"欄位 {name} 缺少或型別不符"
    for name in ("excluded", "full", "selected", "assigned", "re2_touched"):
        if not all(isinstance(item, str) for item in report[name]):
            return f"欄位 {name} 含非字串"
    for row in report["results"]:
        if not isinstance(row, dict) or not isinstance(row.get("nodeid"), str) or not isinstance(row.get("outcome"), str) \
                or isinstance(row.get("duration"), bool) or not isinstance(row.get("duration"), (int, float)):
            return "欄位 results 格式不符"
    if "collect_skips" in report:
        skips = report["collect_skips"]
        if not isinstance(skips, list) or any(
            not isinstance(row, dict) or not isinstance(row.get("nodeid"), str) or not isinstance(row.get("reason"), str)
            for row in skips
        ):
            return "欄位 collect_skips 格式不符"
    return None


def load_shard_inputs(reports: Path) -> list[ShardInput]:
    """讀取目錄下每個含 `shard.json` 或 `junit.xml` 的資料夾（artifact 各自一層，或直接就是該目錄）。"""
    reports = Path(reports)
    found = sorted({path.parent for name in (REPORT_NAME, JUNIT_NAME) for path in reports.rglob(name)}) if reports.is_dir() else []
    inputs: list[ShardInput] = []
    for directory in found:
        errors: list[str] = []
        report: dict[str, Any] | None = None
        junit: ET.Element | None = None
        if (directory / REPORT_NAME).is_file():
            try:
                payload = _read_json(directory / REPORT_NAME)
                problem = _valid_report(payload)
                if problem:
                    errors.append(f"{REPORT_NAME} 不合格式：{problem}")
                else:
                    report = payload
            except ShardError as exc:
                errors.append(str(exc))
        if (directory / JUNIT_NAME).is_file():
            try:
                junit = ET.parse(directory / JUNIT_NAME).getroot()
            except (OSError, ET.ParseError) as exc:
                errors.append(f"{JUNIT_NAME} 無法解析：{exc}")
        inputs.append(ShardInput(directory.name, directory, report, junit, tuple(errors)))
    return sorted(inputs, key=lambda item: (item.index, item.name))


# ---------------------------------------------------------------- 核對


@dataclass(frozen=True)
class Expectation:
    env: str
    scope: str
    shards: int
    needs_result: str | None
    commit: str | None
    weights: Weights
    re2_installed: bool
    excluded: tuple[str, ...] | None
    re2_files: frozenset[str] | None
    forbid_skips: bool = False


@dataclass
class Outcome:
    problems: list[str] = field(default_factory=list)
    collected: int = 0
    executed: int = 0
    duplicates: int = 0
    rows: list[tuple[int, int, float, float]] = field(default_factory=list)
    stale: list[str] = field(default_factory=list)


def _some(items: Iterable[str]) -> str:
    listed = list(items)
    more = f" …共 {len(listed)} 支" if len(listed) > _SHOW else ""
    return "、".join(listed[:_SHOW]) + more


def _missing(expected: Iterable[str], actual: Iterable[str]) -> list[str]:
    return list((Counter(expected) - Counter(actual)).elements())


def _allowed_collect_skip_modules(expect: Expectation) -> frozenset[str]:
    """只有明確以模組路徑（不含 `::`）列入排除清單者，才允許收集階段整檔跳過；排除單一測試項目不得藏匿整檔跳過。"""
    if expect.excluded is None:
        return frozenset()
    return frozenset(item.replace("\\", "/") for item in expect.excluded if "::" not in item)


def _collect_skip_entries(report: dict[str, Any]) -> list[tuple[str, str]]:
    return [
        (row["nodeid"].replace("\\", "/"), row["reason"])
        for row in report.get("collect_skips", [])
    ]


def _junit_problems(label: str, item: ShardInput, executed: list[str], expect: Expectation) -> list[str]:
    if item.junit is None:
        return [f"{label}沒有可用的 junit"]
    problems: list[str] = []
    actual: Counter[tuple[str, str]] = Counter()
    junit_collect_skips: list[tuple[str, str]] = []
    for case in item.junit.iter("testcase"):
        kinds = {child.tag for child in case}
        key = (case.get("classname") or "", case.get("name") or "")
        if kinds & {"failure", "error"}:
            problems.append(f"{label}的 junit 有失敗或錯誤：{'.'.join(filter(None, key))}")
        elif not key[0] and kinds == {"skipped"}:
            skip_el = case.find("skipped")
            reason = ((skip_el.text or "").strip() if skip_el is not None else "") or (
                (skip_el.get("message") or "").strip() if skip_el is not None else ""
            ) or "collection skipped"
            junit_collect_skips.append((key[1], reason))
            continue  # 模組層 importorskip：整個檔案在收集階段略過，不是一支測試
        actual[key] += 1
    if expect.forbid_skips and junit_collect_skips:
        allowed_nodes = _allowed_collect_skip_modules(expect)
        recorded_nodes = {nodeid for nodeid, _ in _collect_skip_entries(item.report or {})}
        allowed_junit = {_junit_module_name(nodeid) for nodeid in (allowed_nodes & recorded_nodes)}
        for mod_name, reason in junit_collect_skips:
            if mod_name not in allowed_junit:
                problems.append(
                    f"{label}的 junit 記錄了未列入排除清單的收集階段整檔跳過：{mod_name}（原因：{reason}）"
                )
    expected = Counter(junit_key(n) for n in executed)
    if expected != actual:
        fewer = [f"{c}::{n}" for c, n in (expected - actual).elements()]
        more = [f"{c}::{n}" for c, n in (actual - expected).elements()]
        problems.append(f"{label}的 junit 與執行紀錄不同：junit 少了 [{_some(fewer)}]，多了 [{_some(more)}]")
    return problems


def _shard_problems(label: str, item: ShardInput, expect: Expectation) -> list[str]:
    """單一批報告本身的條件（不含跨批比對）。"""
    report = item.report
    assert report is not None
    problems: list[str] = []
    for name, wanted in (("env", expect.env), ("scope", expect.scope), ("count", expect.shards)):
        if report[name] != wanted:
            problems.append(f"{label}的 {name} 是 {report[name]!r}，應為 {wanted!r}")
    if expect.commit is not None and report.get("commit") != expect.commit:
        problems.append(f"{label}測的提交是 {report.get('commit')!r}，應為 {expect.commit!r}")
    if report["re2_installed"] is not expect.re2_installed:
        problems.append(f"{label}的 re2 安裝狀態是 {report['re2_installed']}，應為 {expect.re2_installed}")
    for error in report["collect_errors"]:
        problems.append(f"{label}收集階段錯誤：{error.get('nodeid') if isinstance(error, dict) else error}")
    if expect.forbid_skips:
        allowed_modules = _allowed_collect_skip_modules(expect)
        for nodeid, reason in _collect_skip_entries(report):
            if nodeid not in allowed_modules:
                problems.append(f"{label}收集階段整檔跳過（未列入排除清單）：{nodeid}（原因：{reason}）")
    if not report["finished"] or report["exit_status"] != 0:
        problems.append(f"{label}的 pytest 沒有正常結束（finished={report['finished']}、結束碼 {report['exit_status']}）")
    if not report["assigned"]:
        problems.append(f"{label}沒有分到任何測試")
    executed = [row["nodeid"] for row in report["results"]]
    if expect.forbid_skips:
        # xfail 可以不執行（run=False）或把失敗算成通過，與 skip 一樣不能悄悄發生；xpassed 表示標記已過期。
        for outcome in ("skipped", "xfailed", "xpassed"):
            rows = [row["nodeid"] for row in report["results"] if row["outcome"] == outcome]
            if rows:
                problems.append(f"{label}有測試的結果是 {outcome}（不得悄悄不跑；確有必要時由命令列排除並列入清單、寫明理由）：{_some(rows)}")
    for row in report["results"]:
        if row["outcome"] not in _GOOD_OUTCOMES:
            problems.append(f"{label}的測試結果是 {row['outcome']}：{row['nodeid']}")
    fewer, more = _missing(report["assigned"], executed), _missing(executed, report["assigned"])
    if fewer:
        problems.append(f"{label}分到但沒有執行：{_some(fewer)}")
    if more:
        problems.append(f"{label}執行了不屬於本批或重複的測試：{_some(more)}")
    return problems + _junit_problems(label, item, executed, expect)


def _selection_problems(reports: dict[int, dict[str, Any]], expect: Expectation) -> tuple[list[str], list[str]]:
    """跨批比對收集結果；回傳（問題、應執行清單）。"""
    problems: list[str] = []
    first_index = min(reports)
    first = reports[first_index]
    # 嚴格模式只以模組集合跨批比對；原因文字含各 runner 的依賴路徑，只作診斷。一般批次不比對（政策不變）。
    first_collect_skips = sorted({nodeid for nodeid, _ in _collect_skip_entries(first)})
    for index, report in sorted(reports.items()):
        for name, text in (("full", "收集到的測試"), ("selected", "選取的測試"), ("excluded", "被命令列排除的測試")):
            if report[name] != first[name]:
                fewer, more = _missing(first[name], report[name]), _missing(report[name], first[name])
                problems.append(
                    f"第 {index} 批與第 {first_index} 批{text}不同（{len(report[name])}／{len(first[name])}）：少了 [{_some(fewer)}]，多了 [{_some(more)}]")
        if expect.forbid_skips and sorted({nodeid for nodeid, _ in _collect_skip_entries(report)}) != first_collect_skips:
            problems.append(f"第 {index} 批與第 {first_index} 批收集階段整檔跳過的模組不同")
    full = first["full"]
    repeated = [n for n, count in Counter(full).items() if count > 1]
    if repeated:
        problems.append(f"收集結果有重複的 nodeid：{_some(repeated)}")
    actual_excluded = (
        [*first["excluded"], *(nodeid for nodeid, _ in _collect_skip_entries(first))]
        if expect.forbid_skips
        else list(first["excluded"])
    )
    if expect.excluded is not None and Counter(actual_excluded) != Counter(expect.excluded):
        problems.append(
            f"被命令列排除的測試與預期不同：多排除 [{_some(_missing(actual_excluded, expect.excluded))}]，"
            f"未排除 [{_some(_missing(expect.excluded, actual_excluded))}]")
    if expect.scope == "all":
        wanted = full
    else:
        files = expect.re2_files or frozenset()
        wanted = [n for n in full if nodeid_file(n) in files]
    if first["selected"] != wanted:
        problems.append(
            f"選取的測試與範圍 {expect.scope} 重算的結果不同：少了 [{_some(_missing(wanted, first['selected']))}]，"
            f"多了 [{_some(_missing(first['selected'], wanted))}]")
    return problems, wanted


def _re2_problems(reports: dict[int, dict[str, Any]], files: frozenset[str]) -> list[str]:
    """無 re2 輪在行程內實測誰走到 re2 接縫：必須都在 re2 輪會跑的檔案內。"""
    touched = sorted({nodeid for report in reports.values() for nodeid in report["re2_touched"]})
    if not touched:
        return ["整套測試沒有實測到任何 re2 接縫呼叫：偵測已失效，無法證明 re2 輪的範圍足夠"]
    outside = [n for n in touched if nodeid_file(n) not in files]
    if outside:
        return [f"下列測試走到 re2 接縫，但不在 re2 輪的範圍內（檢查 scripts/ci/re2_scope.py 的判定）：{_some(outside)}"]
    return []


def verify(inputs: list[ShardInput], expect: Expectation) -> Outcome:
    outcome = Outcome()
    problems = outcome.problems
    if expect.needs_result is not None and expect.needs_result != "success":
        problems.append(f"分批 job 的結果是 {expect.needs_result!r}，不是 'success'（有批次失敗、被取消或被略過）")

    reports: dict[int, dict[str, Any]] = {}
    for item in inputs:
        problems.extend(f"{item.name}：{error}" for error in item.errors)
        if item.report is None:
            problems.append(f"{item.name} 沒有可用的 {REPORT_NAME}")
            continue
        label = f"第 {item.index} 批"
        if item.index in reports:
            problems.append(f"{label}有兩份以上的報告：{item.name}")
            continue
        if not 1 <= item.index <= expect.shards:
            problems.append(f"{item.name} 的批號 {item.index} 不在 1～{expect.shards}")
            continue
        reports[item.index] = item.report
        problems.extend(_shard_problems(label, item, expect))
    for index in range(1, expect.shards + 1):
        if index not in reports:
            problems.append(f"第 {index} 批沒有上傳報告")
    if not reports:
        return outcome

    selection, wanted = _selection_problems(reports, expect)
    problems.extend(selection)
    executed = Counter(row["nodeid"] for report in reports.values() for row in report["results"])
    outcome.collected = len(wanted)
    outcome.executed = sum(executed.values())
    outcome.duplicates = sum(count - 1 for count in executed.values() if count > 1)
    never = [n for n in wanted if n not in executed]
    if never:
        problems.append(f"收集到但沒有任何一批執行：{_some(never)}")
    twice = [n for n, count in executed.items() if count > 1]
    if twice:
        problems.append(f"執行超過一次：{_some(twice)}")
    unknown = sorted(set(executed) - set(wanted))
    if unknown:
        problems.append(f"執行了不在選取範圍的測試：{_some(unknown)}")

    planned = [0.0] * expect.shards
    try:
        plan = build_plan(wanted, expect.weights, expect.shards)
    except ShardError as exc:
        problems.append(f"無法依目前的權重檔重算分批：{exc}")
    else:
        planned = plan.planned_s
        for index, report in sorted(reports.items()):
            if report["assigned"] != plan.shards[index - 1]:
                problems.append(f"第 {index} 批的分配與依權重檔重算的結果不同")
    outcome.rows = [
        (index, len(report["results"]), planned[index - 1], sum(row["duration"] for row in report["results"]))
        for index, report in sorted(reports.items())
    ]
    outcome.stale = stale_weight_files(reports[min(reports)]["full"], expect.weights)
    if expect.scope == "all" and expect.re2_files is not None:
        problems.extend(_re2_problems(reports, expect.re2_files))
    return outcome


# ---------------------------------------------------------------- 合併產物


def _full_order(inputs: list[ShardInput]) -> dict[str, int]:
    for item in inputs:
        if item.report is not None:
            return {nodeid: position for position, nodeid in enumerate(item.report["full"])}
    raise ShardError("沒有任何一批的報告可合併")


def _write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def write_merged_junit(inputs: list[ShardInput], out: Path) -> None:
    """把各批 junit 合成一份，testcase 依整套的收集順序排列（與整套跑一次的檔案同形）。"""
    order = {junit_key(nodeid): position for nodeid, position in _full_order(inputs).items()}
    totals: Counter[str] = Counter()
    elapsed = 0.0
    cases: list[ET.Element] = []
    modules: set[str] = set()
    stamps: list[str] = []
    for item in inputs:
        if item.junit is None:
            raise ShardError(f"{item.name} 沒有 junit，無法合併")
        for suite in item.junit.iter("testsuite"):
            for name in ("errors", "failures", "skipped", "tests"):
                totals[name] += int(suite.get(name) or 0)
            elapsed += float(suite.get("time") or 0)
            stamps.extend(filter(None, [suite.get("timestamp")]))
            for case in suite.iter("testcase"):
                # 模組層略過（classname 為空）是收集階段的紀錄，每一批都有一列；合併後只留一列。
                if not case.get("classname"):
                    if case.get("name") in modules:
                        totals.subtract({"tests": 1, "skipped": 1 if case.find("skipped") is not None else 0})
                        continue
                    modules.add(case.get("name") or "")
                cases.append(case)
    cases.sort(key=lambda case: order.get((case.get("classname") or "", case.get("name") or ""), len(order)))
    root = ET.Element("testsuites", name="pytest tests")
    attributes = {"name": "pytest", **{name: str(totals[name]) for name in ("errors", "failures", "skipped", "tests")}, "time": f"{elapsed:.3f}"}
    if stamps:
        attributes["timestamp"] = min(stamps)
    ET.SubElement(root, "testsuite", attributes).extend(cases)
    Path(out).parent.mkdir(parents=True, exist_ok=True)
    ET.ElementTree(root).write(out, encoding="utf-8", xml_declaration=True)


def _sum_tallies(reports: list[dict[str, Any]], name: str) -> dict[str, dict[str, int]]:
    total: dict[str, Counter[str]] = {}
    for report in reports:
        for group, tally in report[name].items():
            total.setdefault(group, Counter({"passed": 0, "failed": 0, "skipped": 0})).update(tally)
    return {group: dict(tally) for group, tally in total.items()}


def write_merged_resource_report(inputs: list[ShardInput], out: Path) -> None:
    """合併各批的 `l1-results.v1` 資源報告。

    `argv` 沿用第 1 批（帶 `--ci-shard`），不會與凍結 selector 相符，因此合併檔與單批檔都不能當出口證據（與原本的定位相同）。
    """
    order = _full_order(inputs)
    reports: list[dict[str, Any]] = []
    for item in inputs:
        payload = _read_json(item.directory / RESOURCE_REPORT_NAME)
        if not isinstance(payload, dict) or payload.get("format") != "l1-results.v1":
            raise ShardError(f"{item.name} 的 {RESOURCE_REPORT_NAME} 不是 l1-results.v1")
        reports.append(payload)
    merged = dict(reports[0])

    def in_order(nodeid: str) -> tuple[int, str]:
        return order.get(nodeid, len(order)), nodeid

    def union(name: str) -> list[str]:
        return list(dict.fromkeys(value for report in reports for value in report[name]))

    merged["collected"] = sorted((n for report in reports for n in report["collected"]), key=in_order)
    merged["results"] = sorted((row for report in reports for row in report["results"]), key=lambda row: in_order(row["nodeid"]))
    merged["deselected"] = [n for n in union("deselected") if n not in order]
    merged["not_collected_platform"] = union("not_collected_platform")
    merged["core_portable_platform_skips"] = union("core_portable_platform_skips")
    merged["counts"] = _sum_tallies(reports, "counts")
    merged["resources"] = _sum_tallies(reports, "resources")
    merged["exit_code"] = max(int(report["exit_code"]) for report in reports)
    merged["finished"] = all(report["finished"] is True for report in reports)
    merged["merged_shards"] = len(reports)
    if any(report.get("provenance") != merged.get("provenance") for report in reports) and isinstance(merged.get("provenance"), dict):
        merged["provenance"] = {**merged["provenance"], "git": {"head": None, "clean": False}}
    _write_text(Path(out), json.dumps(merged, indent=2, sort_keys=True) + "\n")


def _slowest(samples: list[Counter[str]]) -> dict[str, float]:
    """逐項取各次執行中最慢的一次。

    hosted runner 的 CPU 快慢差異大：吃 CPU 的測試在慢機器上實測慢到 1.6 倍以上，等待型的測試幾乎不變。取平均會把吃 CPU 的測試
    湊在同一批，碰上慢機器時整批超時；以最慢值平衡，各批的最壞情況才會接近。
    """
    return {name: max(sample[name] for sample in samples) for name in sorted(set().union(*samples))}


def update_weights(path: Path, env: str, runs: Sequence[list[ShardInput]], *, source: str, unit_detail_s: float) -> None:
    """以一次或多次 CI 的實測耗時（逐檔取最慢的一次）重寫一個環境的權重；其他環境不動。

    只有可能需要拆開的大檔才記到類別／函式層級。
    """
    file_samples: list[Counter[str]] = []
    unit_samples: list[Counter[str]] = []
    count_samples: list[int] = []
    for inputs in runs:
        rows = [row for item in inputs if item.report is not None for row in item.report["results"]]
        if not rows:
            raise ShardError("報告裡沒有任何執行結果")
        file_samples.append(Counter())
        unit_samples.append(Counter())
        count_samples.append(len(rows))
        for row in rows:
            file_samples[-1][nodeid_file(row["nodeid"])] += row["duration"]
            unit_samples[-1][nodeid_unit(row["nodeid"])] += row["duration"]
    files, units = _slowest(file_samples), _slowest(unit_samples)
    path = Path(path)
    payload = _read_json(path) if path.exists() else {"schema": WEIGHTS_SCHEMA, "environments": {}}
    payload["environments"][env] = {
        "source": source,
        "default_test_s": max(round(sum(files.values()) * len(count_samples) / sum(count_samples), 2), 0.01),
        "files": {name: round(value, 1) for name, value in files.items()},
        # 不到 1 秒的單元不記：拆檔時由「檔案剩餘權重依測試數分攤」涵蓋。
        "units": {name: round(value, 1) for name, value in units.items()
                  if value >= 1.0 and files[nodeid_file(name)] >= unit_detail_s},
    }
    _write_text(path, json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=True) + "\n")
    load_weights(path, env)


# ---------------------------------------------------------------- CLI


def git_head(repo: Path) -> str | None:
    try:
        run = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30, check=True)
    except (OSError, subprocess.SubprocessError):
        return None
    return run.stdout.strip() or None


def _sibling(name: str) -> Any:
    """同目錄的模組：以腳本執行時 `scripts.ci` 不是套件，改由檔案所在目錄匯入。"""
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    try:
        return importlib.import_module(name)
    finally:
        sys.path.pop(0)


def _related_files() -> frozenset[str]:
    return frozenset(_sibling("re2_scope").related_test_files(REPO))


def _expected_exclusions(args: argparse.Namespace) -> tuple[str, ...] | None:
    if args.expect_excluded_file is not None:
        return tuple(_sibling("exclusions").load(args.expect_excluded_file))
    return None if args.expect_excluded is None else tuple(args.expect_excluded)


def _summary(args: argparse.Namespace, outcome: Outcome) -> str:
    lines = [
        f"### {args.env}／{args.scope}：{'通過' if not outcome.problems else '失敗'}",
        "",
        f"收集 {outcome.collected} 支、執行 {outcome.executed} 支、重複 {outcome.duplicates} 支。",
        "",
        "| 批 | 測試數 | 預估（分） | 實測（分） |",
        "|---|---|---|---|",
        *(f"| {index} | {count} | {planned / 60:.1f} | {actual / 60:.1f} |" for index, count, planned, actual in outcome.rows),
    ]
    if outcome.stale:
        lines += ["", f"權重檔有 {len(outcome.stale)} 個檔案已不存在（只影響平衡）：{_some(outcome.stale)}"]
    if outcome.problems:
        lines += ["", "問題：", *(f"- {problem}" for problem in outcome.problems)]
    return "\n".join(lines) + "\n"


def _cmd_verify(args: argparse.Namespace) -> int:
    inputs = load_shard_inputs(args.reports)
    expect = Expectation(
        env=args.env, scope=args.scope, shards=args.shards, needs_result=args.needs_result, commit=git_head(Path.cwd()),
        weights=load_weights(args.weights, args.env), re2_installed=args.expect_re2 == "present",
        excluded=_expected_exclusions(args),
        re2_files=_related_files() if args.scope == "re2" or args.check_re2_scope else None,
        forbid_skips=args.forbid_skips,
    )
    outcome = verify(inputs, expect)
    # 合併檔在有問題時也盡量寫出（供診斷）；寫不出來本身就是問題。
    for target, writer in ((args.merged_junit, write_merged_junit), (args.merged_resource_report, write_merged_resource_report)):
        if target is not None:
            try:
                writer(inputs, target)
            except (ShardError, OSError, KeyError, TypeError, ValueError) as exc:
                outcome.problems.append(f"無法寫出合併檔 {target}：{type(exc).__name__}: {exc}")
    text = _summary(args, outcome)
    print(text)
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with open(summary_path, "a", encoding="utf-8", errors="backslashreplace") as handle:
            handle.write(text)
    return 1 if outcome.problems else 0


def _cmd_weights(args: argparse.Namespace) -> int:
    runs = [load_shard_inputs(directory) for directory in args.reports]
    update_weights(args.weights, args.env, runs, source=args.source, unit_detail_s=args.unit_detail_s)
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("verify", help="核對全部批次：每支收集到的測試恰好執行一次")
    check.add_argument("--scope", choices=("all", "re2"), default="all")
    check.add_argument("--shards", type=int, required=True, help="預期批數（不採報告自報的數字）")
    check.add_argument("--needs-result", help="分批 job 的 needs.<job>.result；不是 success 就失敗")
    check.add_argument("--expect-re2", choices=("present", "absent"), required=True)
    exclusions = check.add_mutually_exclusive_group()
    exclusions.add_argument("--expect-excluded", nargs="+", metavar="NODEID", help="命令列排除（-m、--deselect）的 nodeid，必須完全相符")
    exclusions.add_argument("--expect-excluded-file", type=Path, metavar="PATH", help="同上，改由附理由的清單檔提供（格式見 exclusions.py）")
    check.add_argument("--forbid-skips", action="store_true", help="只接受 passed：skip、xfail 也算失敗（不執行的測試只能由清單列出）")
    check.add_argument("--check-re2-scope", action="store_true", help="核對實測走到 re2 接縫的測試都在 re2 輪範圍內")
    check.add_argument("--merged-junit", type=Path)
    check.add_argument("--merged-resource-report", type=Path)
    check.add_argument("--reports", type=Path, required=True, help="各批報告所在目錄（每批一個子目錄）")
    check.set_defaults(run=_cmd_verify)
    weigh = commands.add_parser("weights", help="以各批實測耗時重產權重檔的一個環境")
    weigh.add_argument("--source", required=True, help="實測來源（run 編號與提交）")
    weigh.add_argument("--unit-detail-s", type=float, default=600.0, help="檔案耗時達此秒數才記到類別／函式層級")
    weigh.add_argument("--reports", type=Path, nargs="+", required=True, help="一次 CI 一個目錄（其下每批一個子目錄）；給多個時逐檔取最慢的一次")
    weigh.set_defaults(run=_cmd_weights)
    for command in (check, weigh):
        command.add_argument("--env", required=True)
        command.add_argument("--weights", type=Path, default=DEFAULT_WEIGHTS)
    args = parser.parse_args(argv)
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    try:
        return args.run(args)
    except ValueError as exc:  # ShardError、ExclusionError、ScopeError
        print(f"::error::{exc}")
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
