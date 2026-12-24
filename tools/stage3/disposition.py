"""Stage 3 案例處置表的唯一 loader 與執行計畫（Stage 3 機制設計 r4 DP-1～DP-3、DP-10、DP-12、EL-6）。

``contracts/stage3_case_disposition.yaml`` 以（出口, 平台, 案）為鍵，每列恰一種處置：

- ``FULL``：兩側都跑，逐呼叫比較；
- ``VERDICT_ONLY``：兩側都跑，只比兩側 verdict；
- ``NA_A``：只跑 B 側（絕對判定），A 側由 adapter 寫 NA 紀錄；
- ``NA_BOTH``：兩側都不跑，由 ``alt_coverage`` 指向的替代證據承擔；
- ``EXTERNAL``：兩側都不跑，由外部證據紀錄承擔（``scoring.external_mode``）。

本模組是比較器（``ab_diff``）、判定器（``ab_verdict``）與各 adapter 讀處置的唯一入口，它們不各自解析契約檔：

- DP-1：檔內逐列列出全部三元組（FULL 也明列），loader 不補任何列、沒有預設處置；
- DP-2：鍵集合必須與分母鎖的三元組集合完全相等；缺列、鎖外列、重複列（不論處置相同或衝突）一律拒收整個檔；
- DP-3：非 FULL 列必須有 ``reason``、``decision_ref``、``alt_coverage``；EXTERNAL 另須 ``execution_location`` 與
  ``scoring.external_mode``；``alt_coverage.kind: none`` 只接受帶 ``special_approval``（擁有者特批）的形式；
  內容改動必須前進 ``approved_revision``（``check_revision_advance``）；
- DP-12：``artifact_under_test.daemon=source_commit_build`` 的列只能是 NA_A；
- ID-4（N-03）：選填欄位 ``daemonless``（只收布林 ``true``）標示「本案不啟動任何 daemon、所以沒有身分列」。必須同時有
  ``reason`` 與 ``decision_ref``，只限會執行的處置（FULL、VERDICT_ONLY）與 contract-blackbox 的案；案的 runner 由呼叫端提供
  的 ``case_runners`` 判定，查不到時拒收（fail closed）；
- DP-10／EL-6：``execution_plan`` 依（出口, 平台, 側, 地點）算出本側交給引擎的案與要寫的 NA 紀錄。

執行期不讀情境檔（``compare: none`` 的守門屬靜態契約測試 T-17a）。錯誤一律以 ``DispositionError`` 拋出，
訊息點名造成拒收的三元組與欄位。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Iterable, Mapping, Sequence

import yaml

CONTRACT_FILE = "contracts/stage3_case_disposition.yaml"

FULL = "FULL"
VERDICT_ONLY = "VERDICT_ONLY"
NA_A = "NA_A"
NA_BOTH = "NA_BOTH"
EXTERNAL = "EXTERNAL"
CODES = (FULL, VERDICT_ONLY, NA_A, NA_BOTH, EXTERNAL)
NON_FULL_CODES = frozenset(CODES) - {FULL}

SIDES = ("a", "b")
# DP-10：各側交給引擎的處置碼（A：FULL＋VO；B：FULL＋VO＋NA_A）；NA_BOTH 與 EXTERNAL 兩側都不交。
ENGINE_CODES: Mapping[str, frozenset[str]] = MappingProxyType({
    "a": frozenset({FULL, VERDICT_ONLY}),
    "b": frozenset({FULL, VERDICT_ONLY, NA_A}),
})

# EL-1：預設地點（本機）；處置表只登記例外。不執行的（側, 案）一律在預設地點寫 NA 紀錄（EL-6）。
DEFAULT_LOCATION = "EL-1"
# A/B 執行地點（EL 代號）：run manifest 的 ``execution_location`` 與交給引擎的列只能是這些值。
ENGINE_LOCATIONS = ("EL-1", "EL-2", "EL-3", "EL-4")
_ENGINE_LOCATION_RE = re.compile(r"EL-[1-4]")
# EXTERNAL 與 NA_BOTH 列可登記 EL 代號以外的外部地點（例如 ``bench-windows``、``a250113-windows``）。
_LOCATION_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")

ALT_COVERAGE_KINDS = ("same_row_b_side", "l1_set", "exit_row", "external", "none")
EXTERNAL_MODES = ("post_release", "pre_release")
ARTIFACT_COMPONENTS = ("daemon", "cli")
RELEASE = "release"
SOURCE_COMMIT_BUILD = "source_commit_build"
ARTIFACT_KINDS = (RELEASE, SOURCE_COMMIT_BUILD)
# ID-4：``daemonless`` 只能標在會執行的處置（完整比較、只比通過與否）與 contract-blackbox 產生端的案。
DAEMONLESS_CODES = (FULL, VERDICT_ONLY)
DAEMONLESS_RUNNER = "contract-blackbox"

_TOP_KEYS = frozenset({"approved_revision", "rows"})
_ROW_REQUIRED = ("exit", "platform", "case_id", "disposition")
_ROW_OPTIONAL = (
    "reason", "alt_coverage", "provider", "decision_ref", "execution_location", "artifact_under_test", "scoring",
    "a02_extra_nodes", "daemonless",
)
_ROW_KEYS = frozenset((*_ROW_REQUIRED, *_ROW_OPTIONAL))
_ALT_KEYS = frozenset({"kind", "ref", "special_approval"})
_NODEID_RE = re.compile(r"[^\s:]+\.py(?:::[^\s:]+)+")

# DP-6：NA 紀錄（``stage3-runner-observation.v2``）。一般已執行 run 的 envelope 仍是 v1；NA 紀錄 v1 不再接受。
NA_RECORD_SCHEMA = "stage3-runner-observation.v2"
NA_VERDICT = "NOT_APPLICABLE"
NA_RECORD_FILE = "runner-observation.json"
NA_RECORD_KEYS = frozenset({"schema_version", "case_id", "runner", "run_index", "verdict", "not_applicable"})
NA_MARKER_KEYS = frozenset({"disposition", "disposition_sha256"})


class DispositionError(ValueError):
    """處置檔、分母鎖或執行計畫參數不合規；訊息點名造成拒收的三元組與欄位。"""


@dataclass(frozen=True)
class DispositionRow:
    """處置表的一列（不可變）。``alt_coverage``、``artifact_under_test``、``scoring`` 為唯讀映射。"""

    exit: str
    platform: str
    case_id: str
    disposition: str
    reason: str | None = None
    alt_coverage: Mapping[str, Any] | None = None
    provider: str | None = None
    decision_ref: str | None = None
    execution_location: str | None = None
    artifact_under_test: Mapping[str, str] | None = None
    scoring: Mapping[str, str] | None = None
    a02_extra_nodes: tuple[str, ...] = ()
    daemonless: bool = False

    @property
    def key(self) -> tuple[str, str, str]:
        return (self.exit, self.platform, self.case_id)

    @property
    def location(self) -> str:
        """登記的執行地點；未登記即預設地點 EL-1。"""
        return self.execution_location or DEFAULT_LOCATION

    @property
    def external_mode(self) -> str | None:
        return None if self.scoring is None else self.scoring.get("external_mode")

    def source_built_components(self) -> tuple[str, ...]:
        """``artifact_under_test`` 中登記為 ``source_commit_build`` 的元件（DP-12）。"""
        if self.artifact_under_test is None:
            return ()
        return tuple(name for name in ARTIFACT_COMPONENTS if self.artifact_under_test.get(name) == SOURCE_COMMIT_BUILD)


@dataclass(frozen=True)
class DispositionTable:
    """已驗證的處置表：``rows`` 以（出口, 平台, 案）為鍵；``sha256`` 為整檔位元組的 SHA256。"""

    rows: Mapping[tuple[str, str, str], DispositionRow]
    sha256: str
    approved_revision: int

    def exit_rows(self, exit_id: str, platform: str) -> dict[str, DispositionRow]:
        """某（出口, 平台）的處置子集 ``{case_id: row}``（DP-7）。"""
        return {
            case_id: row for (row_exit, row_platform, case_id), row in self.rows.items()
            if row_exit == exit_id and row_platform == platform
        }


@dataclass(frozen=True)
class ExecutionPlan:
    """DP-10／EL-6：本側在本地點交給引擎的案（``run_ids``）與要寫的 NA 紀錄（``na_rows``：案 → 處置碼）。

    ``not_in_segment`` 為本側應執行、但登記在其他地點的案（EL-6 的「不屬本段」）；NA 紀錄只在預設地點寫，
    所以預設地點以外的段，本側不執行的案也列在這裡。
    """

    exit_id: str
    platform: str
    side: str
    location: str
    run_ids: tuple[str, ...]
    na_rows: Mapping[str, str]
    not_in_segment: tuple[str, ...]
    disposition_sha256: str


# ---------------------------------------------------------------- YAML（拒收重複鍵）


class _StrictLoader(yaml.SafeLoader):
    """SafeLoader，但同一映射出現重複鍵時拒收（PyYAML 預設會靜默取後者）。"""


def _construct_mapping(loader: _StrictLoader, node: yaml.MappingNode, deep: bool = False) -> dict[Any, Any]:
    loader.flatten_mapping(node)
    result: dict[Any, Any] = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node, deep=deep)
        try:
            duplicated = key in result
        except TypeError as exc:
            raise DispositionError(f"處置檔含不可雜湊的鍵：{exc}") from exc
        if duplicated:
            raise DispositionError(f"處置檔同一映射有重複鍵：{key!r}（第 {key_node.start_mark.line + 1} 行）")
        result[key] = loader.construct_object(value_node, deep=deep)
    return result


_StrictLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _construct_mapping)


def _parse_yaml(data: bytes, label: str) -> Any:
    if not isinstance(data, (bytes, bytearray)):
        raise DispositionError(f"{label} 必須是位元組")
    try:
        return yaml.load(bytes(data).decode("utf-8"), Loader=_StrictLoader)  # noqa: S506 — SafeLoader 子類
    except DispositionError:
        raise
    except (UnicodeError, yaml.YAMLError, RecursionError) as exc:
        raise DispositionError(f"{label} 不是合法的 UTF-8 YAML：{type(exc).__name__}") from exc


# ---------------------------------------------------------------- 分母鎖


def lock_triples(lock: Mapping[str, Any]) -> list[tuple[str, str, str]]:
    """分母鎖（``stage3_required_cases.lock.json`` 的內容）的全部（出口, 平台, 案）三元組；形狀不符即拒收。"""
    exits = lock.get("exits") if isinstance(lock, Mapping) else None
    if not isinstance(exits, Mapping) or not exits:
        raise DispositionError("分母鎖缺少 exits")
    triples: list[tuple[str, str, str]] = []
    for exit_id, platforms in exits.items():
        if not isinstance(exit_id, str) or not exit_id or not isinstance(platforms, Mapping) or not platforms:
            raise DispositionError(f"分母鎖的出口形狀不符：{exit_id!r}")
        for platform, entry in platforms.items():
            case_ids = entry.get("case_ids") if isinstance(entry, Mapping) else None
            if (not isinstance(platform, str) or not platform or not isinstance(case_ids, list)
                    or not all(isinstance(case_id, str) and case_id for case_id in case_ids)
                    or len(set(case_ids)) != len(case_ids)):
                raise DispositionError(f"分母鎖的案例清單形狀不符：{exit_id} {platform!r}")
            triples.extend((exit_id, platform, case_id) for case_id in case_ids)
    return sorted(triples)


# ---------------------------------------------------------------- 列驗證


def _label(row: Mapping[str, Any], index: int) -> str:
    parts = [row.get(name) for name in ("exit", "platform", "case_id")]
    if all(isinstance(part, str) and part for part in parts):
        return " ".join(parts)  # type: ignore[arg-type]
    shown = " ".join(str(part) for part in parts if part is not None)
    return f"rows[{index}]" + (f" ({shown})" if shown else "")


def _nonempty_text(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip())


def _row_problems(row: Any, index: int) -> tuple[list[str], DispositionRow | None]:
    """驗證單列；回傳（問題清單, 解析後的列）。有任何問題時解析結果為 ``None``。"""
    if not isinstance(row, Mapping):
        return [f"rows[{index}]: 列必須是映射"], None
    label = _label(row, index)
    problems: list[str] = []

    def bad(detail: str) -> None:
        problems.append(f"{label}: {detail}")

    unknown = sorted(str(key) for key in row if key not in _ROW_KEYS)
    if unknown:
        bad(f"未知欄位 {', '.join(unknown)}")
    for name in _ROW_REQUIRED:
        if not _nonempty_text(row.get(name)):
            bad(f"缺少或空白的必填欄位 {name}")
    code = row.get("disposition")
    if not isinstance(code, str):
        # 先驗型別：list／dict 不可雜湊，直接查集合會洩漏 TypeError。
        if code is not None:
            bad(f"disposition 必須是字串：{code!r}")
        code = None
    elif code not in CODES:
        bad(f"disposition 不是 {'／'.join(CODES)}：{code!r}")
    non_full = code in NON_FULL_CODES

    for name in ("reason", "decision_ref", "provider"):
        if name in row and not _nonempty_text(row.get(name)):
            bad(f"{name} 必須是非空字串")
    if non_full:
        for name in ("reason", "decision_ref", "alt_coverage"):
            if name not in row or row.get(name) is None:
                bad(f"非 FULL 列（{code}）缺少 {name}")

    alt = row.get("alt_coverage")
    alt_value: Mapping[str, Any] | None = None
    if "alt_coverage" in row and alt is not None:
        if not isinstance(alt, Mapping):
            bad("alt_coverage 必須是映射")
        else:
            extra = sorted(str(key) for key in alt if key not in _ALT_KEYS)
            if extra:
                bad(f"alt_coverage 有未知欄位 {', '.join(extra)}")
            kind = alt.get("kind")
            if kind not in ALT_COVERAGE_KINDS:
                bad(f"alt_coverage.kind 不是 {'／'.join(ALT_COVERAGE_KINDS)}：{kind!r}")
            if not _nonempty_text(alt.get("ref")):
                bad("alt_coverage.ref 必須是非空字串")
            approval = alt.get("special_approval")
            if kind == "none":
                # DP-3／DP-5：kind: none 只接受擁有者特批（例如 win-task-72h 的 OD-113）。
                if not _nonempty_text(approval):
                    bad("alt_coverage.kind: none 必須帶非空的 special_approval（擁有者特批）")
            elif "special_approval" in alt:
                bad("special_approval 只用於 alt_coverage.kind: none")
            alt_value = MappingProxyType(dict(alt))
    elif "alt_coverage" in row and non_full:
        bad(f"非 FULL 列（{code}）缺少 alt_coverage")

    location = row.get("execution_location")
    if "execution_location" in row:
        if not isinstance(location, str) or _LOCATION_RE.fullmatch(location) is None:
            bad(f"execution_location 不是合法的地點代號：{location!r}")
        elif code in (FULL, VERDICT_ONLY, NA_A) and _ENGINE_LOCATION_RE.fullmatch(location) is None:
            # 交給引擎的列只能登記 A/B 執行地點（EL 代號），否則任何一段都不會執行它。
            bad(f"交給引擎的列（{code}）execution_location 必須是 EL 代號：{location!r}")
    if code == EXTERNAL and ("execution_location" not in row or location is None):
        bad("EXTERNAL 列缺少 execution_location")

    scoring = row.get("scoring")
    scoring_value: Mapping[str, str] | None = None
    if code == EXTERNAL:
        if "scoring" not in row or scoring is None:
            bad("EXTERNAL 列缺少 scoring.external_mode")
        elif not isinstance(scoring, Mapping) or set(scoring) != {"external_mode"}:
            bad("EXTERNAL 列的 scoring 必須恰為 {external_mode}（缺少 scoring.external_mode）")
        elif scoring.get("external_mode") not in EXTERNAL_MODES:
            bad(f"scoring.external_mode 不是 {'／'.join(EXTERNAL_MODES)}：{scoring.get('external_mode')!r}")
        else:
            scoring_value = MappingProxyType(dict(scoring))
    elif "scoring" in row:
        bad("scoring 只用於 EXTERNAL 列")

    artifact = row.get("artifact_under_test")
    artifact_value: Mapping[str, str] | None = None
    if "artifact_under_test" in row:
        if (not isinstance(artifact, Mapping) or set(artifact) != set(ARTIFACT_COMPONENTS)
                or any(artifact.get(name) not in ARTIFACT_KINDS for name in ARTIFACT_COMPONENTS)):
            bad("artifact_under_test 必須恰為 {daemon, cli}，值為 release 或 source_commit_build")
        else:
            artifact_value = MappingProxyType(dict(artifact))
            if artifact.get("daemon") == SOURCE_COMMIT_BUILD and code != NA_A:
                # DP-12：受測 daemon 不是本側 release 時 A 側不代表基線，只能 NA_A（B 側絕對判定）。
                bad(f"artifact_under_test.daemon=source_commit_build 只允許 NA_A，不得為 {code}")

    nodes = row.get("a02_extra_nodes")
    node_values: tuple[str, ...] = ()
    if "a02_extra_nodes" in row:
        if (not isinstance(nodes, list) or not nodes
                or not all(isinstance(node, str) and _NODEID_RE.fullmatch(node) for node in nodes)
                or len(set(nodes)) != len(nodes)):
            bad("a02_extra_nodes 必須是不重複的 pytest nodeid 清單")
        else:
            node_values = tuple(nodes)

    daemonless = False
    if "daemonless" in row:
        if row["daemonless"] is not True:
            # 不用 == 或 isinstance：1 == True、isinstance(True, int) 都成立，會放過 1。
            bad(f"daemonless 只收布林 true：{row['daemonless']!r}")
        else:
            daemonless = True
            for name in ("reason", "decision_ref"):
                if name not in row:
                    bad(f"daemonless 列缺少 {name}")
            if code is not None and code not in DAEMONLESS_CODES:
                bad(f"daemonless 只用於會執行的處置（{'／'.join(DAEMONLESS_CODES)}），不得為 {code}")

    if problems:
        return problems, None
    return [], DispositionRow(
        exit=row["exit"], platform=row["platform"], case_id=row["case_id"], disposition=code,
        reason=row.get("reason"), alt_coverage=alt_value, provider=row.get("provider"),
        decision_ref=row.get("decision_ref"), execution_location=location if "execution_location" in row else None,
        artifact_under_test=artifact_value, scoring=scoring_value, a02_extra_nodes=node_values, daemonless=daemonless,
    )


def _document(data: bytes) -> Mapping[str, Any]:
    doc = _parse_yaml(data, "處置檔")
    if not isinstance(doc, Mapping):
        raise DispositionError("處置檔根節點必須是映射")
    keys = set(doc)
    if keys != _TOP_KEYS:
        missing = sorted(_TOP_KEYS - keys)
        extra = sorted(str(key) for key in keys - _TOP_KEYS)
        raise DispositionError(f"處置檔頂層鍵不符：缺少 {missing}、多出 {extra}")
    revision = doc.get("approved_revision")
    if type(revision) is not int or revision < 1:
        raise DispositionError("approved_revision 必須是 ≥ 1 的整數")
    if not isinstance(doc.get("rows"), list):
        raise DispositionError("rows 必須是清單")
    return doc


def _daemonless_runner_problem(row: DispositionRow, case_runners: Mapping[str, str] | None) -> str | None:
    """ID-4：``daemonless`` 列的案必須是 contract-blackbox 的案；沒有 runner 對應或查不到時一律不接受（fail closed）。"""
    if case_runners is None:
        return (f"{' '.join(row.key)}: daemonless 需要案例的 runner 對應（case_runners）才能確認是 "
                f"{DAEMONLESS_RUNNER} 的案")
    runner = case_runners.get(row.case_id)
    if runner != DAEMONLESS_RUNNER:
        return (f"{' '.join(row.key)}: daemonless 只用於 {DAEMONLESS_RUNNER} 的案，這個案的 runner 是 {runner!r}")
    return None


def parse_disposition(data: bytes, *, lock: Mapping[str, Any],
                      case_runners: Mapping[str, str] | None = None) -> DispositionTable:
    """由凍結位元組解析並驗證處置表（DP-1～DP-3、DP-12、ID-4）；任何問題都拒收整個檔。

    ``case_runners``（``runner_by_case`` 的結果）只在表內有 ``daemonless`` 列時用來確認該案是 contract-blackbox 的案；
    沒有 ``daemonless`` 列時不讀。有 ``daemonless`` 列卻沒有提供時拒收。
    """
    return _table_from_document(_document(data), data, lock, case_runners)


def _table_from_document(doc: Mapping[str, Any], data: bytes, lock: Mapping[str, Any],
                         case_runners: Mapping[str, str] | None) -> DispositionTable:
    expected = lock_triples(lock)
    expected_set = set(expected)
    problems: list[str] = []
    parsed: dict[tuple[str, str, str], DispositionRow] = {}
    seen: dict[tuple[str, str, str], int] = {}
    for index, raw in enumerate(doc["rows"]):
        row_problems, row = _row_problems(raw, index)
        problems.extend(row_problems)
        if row is None:
            continue
        key = row.key
        seen[key] = seen.get(key, 0) + 1
        if seen[key] == 2:
            # DP-2：重複列不論處置相同或衝突都拒收，不取其一。
            problems.append(f"{' '.join(key)}: 重複列（同一三元組出現兩次以上）")
        if key not in expected_set:
            problems.append(f"{' '.join(key)}: 鎖外列（三元組不在分母鎖內）")
        if row.daemonless:
            runner_problem = _daemonless_runner_problem(row, case_runners)
            if runner_problem is not None:
                problems.append(runner_problem)
        parsed.setdefault(key, row)
    for key in expected:
        if key not in seen:
            # DP-2：缺列不補 FULL。
            problems.append(f"{' '.join(key)}: 缺列（分母鎖的三元組沒有對應列）")
    if problems:
        raise DispositionError("處置檔不合規，拒收整個檔：\n" + "\n".join(problems))
    return DispositionTable(
        rows=MappingProxyType({key: parsed[key] for key in expected}),
        sha256=hashlib.sha256(bytes(data)).hexdigest(),
        approved_revision=doc["approved_revision"],
    )


def load_disposition(path: Path | str, *, lock: Mapping[str, Any],
                     case_runners: Mapping[str, str] | None = None) -> DispositionTable:
    """讀一次處置檔位元組並驗證；``table.sha256`` 即這份位元組的 SHA256。``case_runners`` 見 ``parse_disposition``。"""
    try:
        data = Path(path).read_bytes()
    except OSError as exc:
        raise DispositionError(f"無法讀取處置檔：{type(exc).__name__}") from exc
    return parse_disposition(data, lock=lock, case_runners=case_runners)


def check_revision_advance(previous: bytes, current: bytes) -> None:
    """DP-3：內容（``approved_revision`` 以外）有改動時 ``approved_revision`` 必須前進；任何情況都不得後退。"""
    before = _document(previous)
    after = _document(current)
    old_revision = before["approved_revision"]
    new_revision = after["approved_revision"]
    if new_revision < old_revision:
        raise DispositionError(f"approved_revision 不得後退：{old_revision} → {new_revision}")
    before_body = {key: value for key, value in before.items() if key != "approved_revision"}
    after_body = {key: value for key, value in after.items() if key != "approved_revision"}
    if before_body != after_body and new_revision == old_revision:
        raise DispositionError(f"處置檔內容有改動但 approved_revision 未前進（仍為 {old_revision}）")


# ---------------------------------------------------------------- 執行計畫（DP-10、EL-6）


def check_engine_location(location: Any) -> str:
    """A/B 執行地點必須是 EL 代號（EL-1～EL-4）；``None`` 視為預設地點 EL-1。"""
    if location is None:
        return DEFAULT_LOCATION
    if not isinstance(location, str) or _ENGINE_LOCATION_RE.fullmatch(location) is None:
        raise DispositionError(f"execution_location 必須是 EL-1～EL-4：{location!r}")
    return location


def execution_plan(table: DispositionTable, exit_id: str, platform: str, side: str, location: str
                   ) -> ExecutionPlan:
    """DP-10：本側在本地點交給引擎的案與要寫的 NA 紀錄；在選案、preflight、spawn 之前呼叫。

    - A 側只交 FULL 與 VERDICT_ONLY；B 側交 FULL、VERDICT_ONLY 與 NA_A；NA_BOTH 與 EXTERNAL 兩側都不交；
    - 交給引擎的集合限於登記在 ``location`` 的列（EL-6）；
    - 不交給引擎的（側, 案）只在預設地點 EL-1 寫 NA 紀錄。
    """
    if not isinstance(table, DispositionTable):
        raise DispositionError("execution_plan 需要 load_disposition 讀出的處置表")
    if side not in SIDES:
        raise DispositionError(f"side 必須是 a 或 b：{side!r}")
    location = check_engine_location(location)
    rows = table.exit_rows(exit_id, platform)
    if not rows:
        raise DispositionError(f"處置表沒有這個（出口, 平台）：{exit_id} {platform}")
    run_ids: list[str] = []
    na_rows: dict[str, str] = {}
    elsewhere: list[str] = []
    for case_id, row in sorted(rows.items()):
        if row.disposition in ENGINE_CODES[side]:
            (run_ids if row.location == location else elsewhere).append(case_id)
        elif location == DEFAULT_LOCATION:
            na_rows[case_id] = row.disposition
        else:
            elsewhere.append(case_id)
    return ExecutionPlan(
        exit_id=exit_id, platform=platform, side=side, location=location, run_ids=tuple(run_ids),
        na_rows=MappingProxyType(na_rows), not_in_segment=tuple(elsewhere), disposition_sha256=table.sha256,
    )


def na_record(case_id: str, *, runner: str, disposition: str, disposition_sha256: str) -> dict[str, Any]:
    """DP-6：v2 NA 紀錄的內容（任何 runner 都用同一格式；``run_index`` 恆為 1）。"""
    return {
        "schema_version": NA_RECORD_SCHEMA,
        "case_id": case_id,
        "runner": runner,
        "run_index": 1,
        "verdict": NA_VERDICT,
        "not_applicable": {"disposition": disposition, "disposition_sha256": disposition_sha256},
    }


# ---------------------------------------------------------------- 凍結位元組（adapter 與 A/B runner 共用）


def _manifest_path(repo_root: Path, value: str) -> Path:
    path = Path(str(value).replace("/", os.sep))
    return path if path.is_absolute() else repo_root / path


def frozen_contract_item(m: Any) -> Any | None:
    """``m.tools`` 中指向處置檔的單檔項目（``{path, sha256}``）。

    沒有時回傳 ``None``（呼叫端不得授予任何 NA／VO 例外）；多於一個時拒收（凍結來源不明確）。
    只被樹項目涵蓋不算：處置檔必須以單檔項目凍結（DP-1）。
    """
    repo_root = Path(m.repo_root).resolve()
    target = (repo_root / CONTRACT_FILE).resolve()
    found: list[Any] = []
    for item in getattr(m, "tools", ()) or ():
        path_value = getattr(item, "path", None)
        if not isinstance(path_value, str) or not path_value or not isinstance(getattr(item, "sha256", None), str):
            continue
        try:
            resolved = _manifest_path(repo_root, path_value).resolve()
        except (OSError, RuntimeError, ValueError):
            continue
        if resolved == target:
            found.append(item)
    if len(found) > 1:
        raise DispositionError(f"處置檔在 m.tools 凍結了不只一次：{CONTRACT_FILE}")
    return found[0] if found else None


def _frozen_lock(m: Any) -> Mapping[str, Any]:
    frozen = getattr(m, "required_cases_lock", None)
    if frozen is None or not isinstance(getattr(frozen, "sha256", None), str):
        raise DispositionError("manifest 沒有凍結的分母鎖（required_cases_lock）")
    try:
        data = _manifest_path(Path(m.repo_root), str(frozen.path)).read_bytes()
    except OSError as exc:
        raise DispositionError(f"無法讀取凍結的分母鎖：{type(exc).__name__}") from exc
    if hashlib.sha256(data).hexdigest() != frozen.sha256:
        raise DispositionError("分母鎖的 SHA256 與凍結值不符")
    try:
        lock = json.loads(data.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise DispositionError(f"分母鎖不是合法的 JSON：{type(exc).__name__}") from exc
    if not isinstance(lock, Mapping):
        raise DispositionError("分母鎖根節點必須是物件")
    return lock


def _frozen_case_runners(m: Any) -> dict[str, str]:
    """``m.case_list`` 凍結的案例清單（讀一次位元組、核對凍結 SHA 後才解析）的 ``{case_id: runner}``（ID-4）。"""
    frozen = getattr(m, "case_list", None)
    if frozen is None or not isinstance(getattr(frozen, "sha256", None), str):
        raise DispositionError("manifest 沒有凍結的案例清單（case_list），無法確認 daemonless 列的案是 contract-blackbox 的案")
    try:
        data = _manifest_path(Path(m.repo_root), str(frozen.path)).read_bytes()
    except OSError as exc:
        raise DispositionError(f"無法讀取凍結的案例清單（case_list）：{type(exc).__name__}") from exc
    if hashlib.sha256(data).hexdigest() != frozen.sha256:
        raise DispositionError("案例清單（case_list）的 SHA256 與凍結值不符")
    try:
        return runner_by_case(data)
    except (UnicodeError, yaml.YAMLError, RecursionError) as exc:
        raise DispositionError(f"案例清單（case_list）不是合法的 UTF-8 YAML：{type(exc).__name__}") from exc


def load_frozen(m: Any) -> DispositionTable | None:
    """讀 ``m.tools`` 凍結的處置檔（讀一次位元組、核對凍結 SHA 後才解析）與凍結的分母鎖。

    處置檔沒有凍結時回傳 ``None``；凍結了但讀不到、SHA 不符或內容不合規時拋 ``DispositionError``。
    """
    item = frozen_contract_item(m)
    if item is None:
        return None
    try:
        data = _manifest_path(Path(m.repo_root), str(item.path)).read_bytes()
    except OSError as exc:
        raise DispositionError(f"無法讀取凍結的處置檔：{type(exc).__name__}") from exc
    if hashlib.sha256(data).hexdigest() != item.sha256:
        raise DispositionError("處置檔的 SHA256 與凍結值不符")
    lock = _frozen_lock(m)
    doc = _document(data)
    # ID-4：只有表內真的有 daemonless 列時才讀凍結的案例清單，沒有登記時既有行為與讀檔範圍都不變。
    declares_daemonless = any(isinstance(row, Mapping) and "daemonless" in row for row in doc["rows"])
    return _table_from_document(doc, data, lock, _frozen_case_runners(m) if declares_daemonless else None)


def manifest_side(m: Any, side: Any) -> str:
    """依 manifest 角色（不依 label）決定 ``execution_plan`` 的側：``baseline`` → a、``candidate`` → b。

    B 對 B 量測兩次都以 ``candidate`` 角色產生，所以兩次都依 B 側計畫執行（NA_A 案兩次都照常執行）。
    """
    role = getattr(side, "role", None)
    if role == "baseline":
        return "a"
    if role == "candidate":
        return "b"
    raise DispositionError("side role is not baseline or candidate")


def plan_for_manifest(m: Any, side: Any, table: DispositionTable) -> ExecutionPlan:
    """adapter 用：以 manifest 的出口、平台、角色與 ``execution_location``（缺值為 EL-1）呼叫 ``execution_plan``。"""
    exit_id = getattr(m, "exit_item_id", None)
    platform = getattr(m, "platform", None)
    if not isinstance(exit_id, str) or not exit_id or not isinstance(platform, str) or not platform:
        raise DispositionError("manifest 沒有 Stage 3 出口或平台")
    return execution_plan(table, exit_id, platform, manifest_side(m, side),
                          check_engine_location(getattr(m, "execution_location", None)))


def runner_by_case(cases: Mapping[str, Any] | Sequence[Mapping[str, Any]] | bytes | Path | str) -> dict[str, str]:
    """``cases.yaml`` 的 ``{case_id: runner}``（suite 經 ``suites.RUNNER_BY_SUITE`` 對應；DP-6 的 runner 核對）。"""
    from tools.stage3.suites import RUNNER_BY_SUITE

    if isinstance(cases, (bytes, bytearray)):
        document: Any = yaml.safe_load(bytes(cases).decode("utf-8"))
    elif isinstance(cases, (Path, str)):
        document = yaml.safe_load(Path(cases).read_bytes().decode("utf-8"))
    else:
        document = cases
    rows: Iterable[Any] = document.get("cases", ()) if isinstance(document, Mapping) else document
    mapping: dict[str, str] = {}
    for row in rows or ():
        if not isinstance(row, Mapping):
            continue
        case_id = row.get("case_id")
        runner = RUNNER_BY_SUITE.get(str(row.get("suite")))
        if isinstance(case_id, str) and case_id and runner is not None:
            mapping[case_id] = runner
    return mapping


__all__ = [
    "ALT_COVERAGE_KINDS",
    "ARTIFACT_COMPONENTS",
    "CODES",
    "CONTRACT_FILE",
    "DAEMONLESS_CODES",
    "DAEMONLESS_RUNNER",
    "DEFAULT_LOCATION",
    "ENGINE_CODES",
    "ENGINE_LOCATIONS",
    "EXTERNAL",
    "EXTERNAL_MODES",
    "FULL",
    "NA_A",
    "NA_BOTH",
    "NA_MARKER_KEYS",
    "NA_RECORD_FILE",
    "NA_RECORD_KEYS",
    "NA_RECORD_SCHEMA",
    "NA_VERDICT",
    "SIDES",
    "SOURCE_COMMIT_BUILD",
    "VERDICT_ONLY",
    "DispositionError",
    "DispositionRow",
    "DispositionTable",
    "ExecutionPlan",
    "check_engine_location",
    "check_revision_advance",
    "execution_plan",
    "frozen_contract_item",
    "load_disposition",
    "load_frozen",
    "lock_triples",
    "manifest_side",
    "na_record",
    "parse_disposition",
    "plan_for_manifest",
    "runner_by_case",
]
