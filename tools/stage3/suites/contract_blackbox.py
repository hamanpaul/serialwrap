"""L1.5 contract-blackbox adapter：每案一個 pytest session，保存原始報告並寫出 T7B runner 觀測 envelope。

行為依 design-5b2 §4 與 design-newwork §7（5B-2）：

- 每案以 ``cases.yaml`` 的 ``source_ref``（單一 nodeid，可為參數化基底）啟動一個 pytest session，
  不套 L1 selector；收集到的參數變體全部歸該案（U1、U14、§7.3 折疊）。
- 判定依保存的 ``source/l1-results.json``，不依 rc；rc 只做一致性檢查（§4.5）。
- 身分有兩種視圖（§4.6、U12）：envelope 的 ``artifacts`` 依 T7B 契約由 release manifest 複本對應，
  只證明這份 run 宣稱屬於哪個 release；``identity["runs"]`` 取自報告 ``deployed_content`` 的起訖量測，
  由 ``verify_run_identity`` 證明實際跑的就是那個 release。
- daemon 行程身分（Stage 3 機制設計 r4 ID-3、ID-4、S-E、S-H、S-J）：兩側的 CLI 都是 Rust、label 都是 ``rust-*``，
  所以 adapter 把 side 角色與本側 daemon implementation 傳進 pytest（``SW_STAGE3_SIDE_ROLE``、
  ``SW_STAGE3_DAEMON_IMPLEMENTATION``），並以 ``SW_STAGE3_DAEMON_ID_LOG`` 指定
  ``source/daemon-identity.ndjson``：harness 每次啟動 daemon 寫一列實測身分。這裡只搬進身分列，判定在
  ``verify_run_identity``：零列記 ``daemon identity missing: <case>``，``auxiliary`` 列不判定。處置表標
  ``daemonless: true`` 的案（本案不啟動 daemon）零列不記違規，並在該案的身分列註記 ``daemonless``；有列時照常核對。
- dev bundle 建置紀錄（S-G、DP-12）：fixture 把每個 bundle 附加到 ``source/source-build.ndjson``，adapter 收成
  比較器讀的 ``source/source-build.json``；沒有建置 bundle 的案兩個檔都沒有。
- 環境佐證（S-I）：非預設執行地點在任何 pytest 之前核對佐證檔，缺漏或不符時整側 INFRA。
- ``invariants`` 恆為空清單（U4 已定，SPEC-GAP）：contract-blackbox 不產生 invariant 證據，
  ``safety_violations`` 恆空不代表做過安全檢查。
- 零 CLI 觀測不由本 adapter 判斷（U2 已定），由 T7B 負責 fail closed；``verdict_only`` 清單案照常執行，
  pytest 沒有任何 CLI 呼叫時觀測檔就是 0 位元組，原樣保存（design-newwork §4.3）。
- 處置（Stage 3 機制設計 r4 DP-10、EL-6；取代 N3 的 ``l15_case_scope`` 清單）：處置只取自 ``m.tools`` 以單檔項目
  凍結的 ``contracts/stage3_case_disposition.yaml``，經 ``tools.stage3.disposition`` 這個唯一 loader 讀出（讀一次
  位元組、核對凍結 SHA 與分母鎖後才解析），再以 manifest 的出口、平台、side 角色（不依 label）與
  ``execution_location``（缺值為 EL-1）呼叫 ``execution_plan``。計畫在 A 配對包清點、release 載入與任何 pytest
  之前決定：不交給引擎的（側, 案）不選節點、不啟動 pytest，在 EL-1 只寫
  ``<case>/contract-blackbox/1/runner-observation.json`` 的 v2 NA 紀錄（帶處置碼與處置檔 SHA），登記在其他地點的
  案在本段什麼都不寫；兩者都不產生 notes、rc、身分列，所以 suite 狀態只由實際執行的案彙總。處置檔凍結了但讀不到、
  SHA 不符或內容不合規時整側 INFRA、不啟動任何 pytest；``m.tools`` 沒有凍結處置檔時不套任何處置（每案照常執行、
  不寫 NA 紀錄；比較器此時同樣不承認任何 NA）。B 對 B 量測兩次都以 ``candidate`` 角色產生，NA_A 案兩次都照常執行。
- 正規化規則檔 ``contracts/ab_normalization.yaml`` 仍須以單檔項目凍結在 ``m.tools``（design-newwork §4.1 第 3 點），
  缺少、雜湊不符或不可解析時整側 INFRA、不啟動任何 pytest。
- notes、envelope 的 ``reason`` 只記例外標籤與受控字串，不含例外訊息與路徑（U9）。例外一律經
  ``safe_text.exception_label``（型別名稱；``HarnessError`` 加受控 code；型別名稱不是 Python 識別字時為
  ``Exception``），case id 與行程 comm 經 ``token_label``／``name_label``（小 PR R1～R9，
  ``tests/test_stage3_no_exception_text.py``）。
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import shutil
import sys
import tempfile
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, Callable

import yaml

from tools.stage3 import ab_pair_tree, release_check
from tools.stage3 import disposition as _disposition
from tools.stage3.safe_text import exception_label, name_label, token_label
from . import (SuiteRun, _aggregate_rc, _finite_clock_value, _read_case_rows, _suite_budget, execution_environment,
               measured_implementation, release_match_paths, under_test_rows)
from .l15_functest import _clock_value, _elapsed_value, _remaining_timeout


RUNNER = "contract-blackbox"
RUN_INDEX = 1
ENVELOPE = "runner-observation.json"
ENVELOPE_SCHEMA = "stage3-runner-observation.v1"
INVARIANT_SCHEMA = "stage3-invariant-evidence.v1"
SOURCE_RELEASE = "source/release-manifest.json"
SOURCE_L1 = "source/l1-results.json"
SOURCE_JUNIT = "source/junit.xml"
SOURCE_CLI = "source/cli-observations.ndjson"
SOURCE_INVARIANTS = "source/invariant-evidence.json"
SOURCE_ROOTS = "source/instance-roots.json"
SOURCE_DAEMON_ID = "source/daemon-identity.ndjson"
SOURCE_BUILD_LOG = "source/source-build.ndjson"
SOURCE_BUILD = "source/source-build.json"
SOURCE_BUILD_SCHEMA = "stage3-source-build.v1"
# 必要來源檔：前六個與 T7B ``ab_diff._RUNNER_FILES["contract-blackbox"]`` 同一組（N1a 加入 instance-roots.json）；
# daemon 身分檔（ID-4）由 adapter 的 ``verify_run_identity`` 把關，比較器不把它列為必要檔。
SOURCE_FILES = (SOURCE_RELEASE, SOURCE_L1, SOURCE_JUNIT, SOURCE_CLI, SOURCE_INVARIANTS, SOURCE_ROOTS, SOURCE_DAEMON_ID)
# 只有 fixture 建置 dev bundle 的案才有（S-G）；存在就列入 envelope 的 ``source_files``，不存在不算缺漏。
_OPTIONAL_SOURCE_FILES = (SOURCE_BUILD_LOG, SOURCE_BUILD)
CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
REPORT_ENV = "SW_RESOURCE_REPORT"
CLI_LOG_ENV = "SW_STAGE3_CLI_LOG"
ROOTS_ENV = "SW_STAGE3_INSTANCE_ROOTS"
# N2／P-11：A 配對包的 daemon 身分規則只在 baseline 側生效；env 指向 A 包的 release-manifest.json 絕對路徑。
PAIR_MANIFEST_ENV = "SW_STAGE3_DAEMON_PAIR_MANIFEST"
# ID-4、ID-7、S-G、S-J：本側身分與證據檔。harness 見到任一個 daemon 身分變數就要求角色與 implementation 齊全。
SIDE_ROLE_ENV = "SW_STAGE3_SIDE_ROLE"
DAEMON_IMPLEMENTATION_ENV = "SW_STAGE3_DAEMON_IMPLEMENTATION"
DAEMON_ID_LOG_ENV = "SW_STAGE3_DAEMON_ID_LOG"
SOURCE_BUILD_LOG_ENV = "SW_STAGE3_SOURCE_BUILD_LOG"
# ID-6：只由測試的白名單呼叫點對子行程宣告；從 A/B 行程繼承來的值會讓受測 daemon 變成不核對，一律移除。
DAEMON_ROLE_ENV = "SW_STAGE3_DAEMON_ROLE"
# U5：contract-blackbox 實際執行的測試碼必須由 T3 凍結在 ``m.tools``，缺少即 fail closed；內容偏離由 T3
# ``verify_frozen`` 逐項重驗（只驗已宣告項）。清單＝選定案 pytest session 內 import、依路徑載入或以子行程
# 執行的 repo 內測試工具碼，含 fixture 以子行程執行的 shell 腳本及其遞移呼叫的 repo 內工具（編排者裁定，不豁免；
# ``tests/test_stage3_blackbox_frozen_deps.py`` 以靜態閉包核對）。產品碼（``sw_core``、``serialwrap``、
# ``serialwrap.py``、``serialwrapd.py``）不在此列，由 A/B manifest 的 artifact 身分處理。
FROZEN_TEST_TREES = (
    "tests/contract_blackbox",
    "tools/stage3",                 # resource_report_plugin 載入 candidate_context
    "tools/uart_stdio_bridge",      # bb_l15 載入 bridge.control
)
FROZEN_TEST_FILES = (
    "tests/conftest.py",
    "tests/ab_env.py",              # 決定 A/B 兩側的 CLI／daemon artifact
    "tests/liveguard.py",
    "tests/resource_report_plugin.py",
    "tests/resource_report.py",
    "tests/windows_home_snapshot.py",
    "realhw/deployed_content.py",
    "scripts/rust/event_latency_measure.py",   # p7-latency-noise 依路徑載入
    "scripts/rust/p7_ab_report.py",            # p7-invariants-evidence-insufficient 以子行程執行
    "scripts/rust/probe_daemon_version.py",    # bb_l15 → prepare_v051_ci_thin_bundles 執行
    # s24-upd-rollback-cross-stage 的 fixture 直接執行；s24-upd-guards 經 bb_l15 → prepare_v051_ci_thin_bundles 執行。
    "scripts/rust/mkbundle.sh",
    # 以下四支由 mkbundle.sh 以 python3 執行（--release-bundle／--with-com0com 分支；靜態閉包不評估旗標，一併凍結）。
    "scripts/rust/check_test_hook_markers.py",
    "scripts/rust/extract_com0com.py",
    "scripts/rust/com0com_digest.py",
    "scripts/rust/release_symbols.py",          # --release-bundle 寫出並驗證符號目錄（v053 S3）
    "scripts/rust/bundle_python_runtime.py",    # mkbundle 組 Stage 1／2 的 py/（v053 E3）
    "scripts/rust/third_party_licenses.py",    # mkbundle 核對第三方授權清單（v053）
    "scripts/rust/check_regex_engine.py",      # mkbundle 核對兩支執行檔的 regex 引擎（v053 R3）
    "scripts/rust/check_link_profile.py",      # mkbundle 核對連結設定：符號版本、RELR、unwind、路徑外洩（v053 R7／R8）
)

# Stage 3 N3（design-newwork §4.1 第 3 點）：正規化規則檔必須以單檔項目 ``{path, sha256}`` 凍結在 ``m.tools``；
# 只被樹項目涵蓋不算。它不是測試碼，不列入 ``FROZEN_TEST_FILES``（U5 測試碼集合）。D-PR1 起 NA 改由處置表決定，
# 這份凍結要求不變。
RULES_FILE = "contracts/ab_normalization.yaml"
NOT_APPLICABLE = _disposition.NA_VERDICT

_SUITE = "contract-blackbox"
_ALLOWED_EXTRA_ARGS = frozenset({"--verbose", "-v"})
_VALID_OUTCOMES = frozenset({"passed", "failed"})
_NODEID = re.compile(
    r"tests/contract_blackbox/(?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_-]+\.py(?:::[A-Za-z_][A-Za-z0-9_]*)+"
)


def _note(notes: list[str], case_id: str, detail: str) -> None:
    notes.append(f"{token_label(case_id)}: {detail}")


def _ids(case_ids: Sequence[str]) -> str:
    """回傳文字中的案例清單；每個 id 都過 ``token_label``（manifest 的 case id 是自由字串）。"""
    return ", ".join(token_label(value) for value in case_ids)


def _strict_int(value: Any) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _nested(value: Any, *keys: str) -> Any:
    current = value
    for key in keys:
        if not isinstance(current, Mapping):
            return None
        current = current.get(key)
    return current


def _read_json_object(path: Path) -> dict[str, Any] | None:
    try:
        if path.is_symlink() or not path.is_file():
            return None
        value = json.loads(path.read_bytes().decode("utf-8"))
    except (OSError, UnicodeError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def _json_bytes(value: Any) -> bytes:
    try:
        text = json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2)
        return (text + "\n").encode("utf-8")
    except UnicodeEncodeError:
        # 原始觀測可能含孤立代理字元；改以 ASCII 跳脫寫出，內容語意不變。
        return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode("ascii")


def _write_new_json(path: Path, value: Any) -> None:
    """以獨佔建立寫出證據檔；既有檔案一律不覆寫。"""
    data = _json_bytes(value)
    with open(path, "xb") as handle:
        handle.write(data)


def _manifest_path(repo_root: Path, value: str) -> Path:
    path = Path(str(value).replace("/", os.sep))
    return path if path.is_absolute() else repo_root / path


def _missing_frozen_code(m: Any) -> list[str]:
    """回傳 ``m.tools`` 未凍結的 contract-blackbox 測試碼（U5）。"""
    repo_root = Path(m.repo_root).resolve()
    trees: list[Path] = []
    files: list[Path] = []
    for item in getattr(m, "tools", ()) or ():
        path_value = getattr(item, "path", None)
        if not isinstance(path_value, str) or not path_value:
            continue
        try:
            resolved = _manifest_path(repo_root, path_value).resolve()
        except (OSError, RuntimeError, ValueError):
            continue
        if isinstance(getattr(item, "tree_sha256", None), str):
            trees.append(resolved)
        elif isinstance(getattr(item, "sha256", None), str):
            files.append(resolved)

    def covered_by_tree(target: Path) -> bool:
        return any(target == tree or tree in target.parents for tree in trees)

    missing: list[str] = []
    for rel in FROZEN_TEST_TREES:
        if not covered_by_tree((repo_root / rel).resolve()):
            missing.append(rel)
    for rel in FROZEN_TEST_FILES:
        target = (repo_root / rel).resolve()
        if target not in files and not covered_by_tree(target):
            missing.append(rel)
    return missing


def _frozen_rules_item(m: Any) -> Any | None:
    """``m.tools`` 中指向規則檔的單檔項目（帶 ``sha256``）；沒有或多於一個時回傳 ``None``。

    只被樹項目（``tree_sha256``）涵蓋不算：design-newwork §4.1 第 3 點要求單檔項目。
    """
    repo_root = Path(m.repo_root).resolve()
    target = (repo_root / RULES_FILE).resolve()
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
    return found[0] if len(found) == 1 else None


def _frozen_rules_problem(m: Any) -> str | None:
    """規則檔必須以單檔項目凍結、位元組雜湊等於凍結值且可解析為 mapping；不符時回傳受控 note。"""
    item = _frozen_rules_item(m)
    if item is None:
        return f"normalization rules are not frozen as a single file: {RULES_FILE}"
    try:
        data = _manifest_path(Path(m.repo_root), str(item.path)).read_bytes()
    except OSError as exc:
        return f"normalization rules unreadable: {exception_label(exc)}"
    if _sha256(data) != item.sha256:
        return "normalization rules sha256 differs from the frozen file"
    try:
        document = yaml.safe_load(data.decode("utf-8"))
    except (UnicodeError, yaml.YAMLError, RecursionError) as exc:
        return f"normalization rules are invalid: {exception_label(exc)}"
    if not isinstance(document, Mapping):
        return "normalization rules are invalid: not a mapping"
    return None


def _side_plan(m: Any, side: Any) -> tuple[_disposition.DispositionTable, _disposition.ExecutionPlan] | None | str:
    """DP-10：本側在本段的執行計畫（處置表, 計畫）。

    ``m.tools`` 沒有凍結處置檔時回傳 ``None``（不套任何處置）；凍結了但無法確立時回傳受控 note（呼叫端整側 INFRA）。
    """
    try:
        table = _disposition.load_frozen(m)
        if table is None:
            return None
        return table, _disposition.plan_for_manifest(m, side, table)
    except Exception as exc:  # noqa: BLE001 — 任何讀取／解析失敗都收斂為受控 note
        return f"case disposition unavailable: {exception_label(exc)}"


def not_applicable_cases(m: Any, side: Any) -> dict[str, str] | None:
    """本側在本段不執行的案 ``{case: 處置碼}``（寫 NA 紀錄的案，以及登記在其他地點的案）。

    供 ``verify_run_identity`` 判斷哪些案免身分列：與 adapter 依同一份凍結處置檔與同一個計畫，不依「缺 run 目錄」
    推斷。``m.tools`` 沒有凍結處置檔時回傳空 dict（adapter 每案照常執行，沒有任何案免列）；處置無法確立時回傳
    ``None``（呼叫端須 fail closed）。
    """
    try:
        loaded = _side_plan(m, side)
    except Exception:
        return None
    if loaded is None:
        return {}
    if isinstance(loaded, str):
        return None
    table, plan = loaded
    try:
        rows = table.exit_rows(plan.exit_id, plan.platform)
        skipped = dict(plan.na_rows)
        skipped.update((case_id, rows[case_id].disposition) for case_id in plan.not_in_segment)
    except Exception:
        return None
    return skipped


def source_built_daemon_cases(m: Any, side: Any) -> frozenset[str]:
    """DP-12：凍結處置登記受測 daemon 為 ``source_commit_build`` 的案。

    沒有凍結處置檔或處置無法確立時回傳空集合：該案照 release 的規則核對，dev bundle 的 daemon 必然不符（fail closed）。
    """
    loaded = _side_plan(m, side)
    if loaded is None or isinstance(loaded, str):
        return frozenset()
    table, plan = loaded
    return frozenset(case_id for case_id, row in table.exit_rows(plan.exit_id, plan.platform).items()
                     if "daemon" in row.source_built_components())


def daemonless_cases(m: Any, side: Any) -> frozenset[str]:
    """ID-4：凍結處置標 ``daemonless`` 的案（本案不啟動 daemon，身分檔零列不算違規）。

    沒有凍結處置檔或處置無法確立時回傳空集合：零列照記 ``daemon identity missing``（fail closed）。
    """
    loaded = _side_plan(m, side)
    if loaded is None or isinstance(loaded, str):
        return frozenset()
    table, plan = loaded
    return _daemonless_in(table, plan)


def _daemonless_in(table: _disposition.DispositionTable, plan: _disposition.ExecutionPlan) -> frozenset[str]:
    return frozenset(case_id for case_id, row in table.exit_rows(plan.exit_id, plan.platform).items() if row.daemonless)


def _load_release(m: Any, side: Any) -> tuple[bytes, dict[str, Any]] | str:
    """讀一次凍結的 release manifest；SHA 不符或不可解析時回傳受控 note。"""
    frozen = side.release_manifest
    path = _manifest_path(Path(m.repo_root), str(frozen.path))
    try:
        data = path.read_bytes()
    except OSError as exc:
        return f"release manifest unreadable: {exception_label(exc)}"
    if _sha256(data) != frozen.sha256:
        return "release manifest sha256 differs from the frozen manifest"
    try:
        document = json.loads(data.decode("utf-8"))
    except (UnicodeError, ValueError, RecursionError) as exc:
        return f"release manifest is invalid: {exception_label(exc)}"
    if not isinstance(document, dict):
        return "release manifest is invalid: not an object"
    return data, document


def _envelope_artifacts(release: Mapping[str, Any], digest: str) -> dict[str, Any]:
    """T7B envelope 視圖：依 release manifest 的 components 對應（U12）。"""
    daemon = _nested(release, "components", "daemon")
    implementation = _nested(daemon, "implementation")
    daemon_view: dict[str, Any] = {"implementation": implementation}
    launcher_sha = _nested(daemon, "launcher", "sha256")
    if launcher_sha is not None:
        daemon_view["sha256"] = launcher_sha
    if implementation == "python":
        daemon_view["tree_sha256"] = _nested(daemon, "package", "tree_sha256")
    return {
        "cli": {"sha256": _nested(release, "components", "cli", "sha256")},
        "daemon": daemon_view,
        "release_manifest_sha256": digest,
    }


def _case_nodeid(repo_root: Path, row: Mapping[str, Any]) -> str | None:
    """以 ``source_ref`` 為本案 nodeid；必須是 repo 內 ``tests/contract_blackbox/`` 下的 ``<path>::<name>``。"""
    source_ref = row.get("source_ref")
    if not isinstance(source_ref, str) or _NODEID.fullmatch(source_ref) is None:
        return None
    file_part = source_ref.split("::", 1)[0]
    if any(part in {".", ".."} for part in file_part.split("/")):
        return None
    try:
        root = repo_root.resolve()
        candidate = (root / Path(file_part.replace("/", os.sep))).resolve()
        candidate.relative_to((root / "tests" / "contract_blackbox").resolve())
    except (OSError, RuntimeError, ValueError):
        return None
    return source_ref


def _owned(nodeid: str, base: str) -> bool:
    return nodeid == base or (nodeid.startswith(base + "[") and nodeid.endswith("]"))


class _Evaluation:
    """單案 ``l1-results.json`` 的判定結果。"""

    def __init__(self) -> None:
        self.report: dict[str, Any] | None = None
        self.verdict: str | None = None
        self.product_fail = False
        self.exit_code: int | None = None
        self.finished = False
        self.problems: list[str] = []
        self.case_results: list[dict[str, str]] = []

    def problem(self, detail: str) -> None:
        if detail not in self.problems:
            self.problems.append(detail)


def _evaluate(
    case_id: str,
    report_path: Path,
    base: str,
    *,
    rc: Any,
    timed_out: Any,
    returned: bool,
) -> _Evaluation:
    """依保存的 l1 結果判定；rc 只做一致性檢查（§4.5）。"""
    ev = _Evaluation()
    report = _read_json_object(report_path)
    ev.report = report
    failed_indices: list[int] = []
    if report is None:
        ev.problem("l1 results missing or invalid")
    else:
        schema_ok = (
            _strict_int(report.get("schema_version")) == 2
            and report.get("format") == "l1-results.v1"
            and report.get("runner") == "pytest"
        )
        if not schema_ok:
            ev.problem("l1 results schema, format or runner is invalid")
        ev.finished = report.get("finished") is True
        if not ev.finished:
            ev.problem("l1 results not finished")
        ev.exit_code = _strict_int(report.get("exit_code"))

        collected_raw = report.get("collected")
        collected = [item for item in collected_raw if isinstance(item, str)] if isinstance(collected_raw, list) else []
        collected_ok = (
            isinstance(collected_raw, list)
            and bool(collected_raw)
            and len(collected) == len(collected_raw)
            and len(set(collected)) == len(collected)
        )
        if not collected_ok:
            ev.problem("l1 results collected set is empty or invalid")
        foreign = [nodeid for nodeid in collected if not _owned(nodeid, base)]
        if foreign:
            ev.problem("l1 results collected a nodeid outside the case")
        deselected = report.get("deselected")
        deselected_ok = isinstance(deselected, list) and not deselected
        if not deselected_ok:
            ev.problem("l1 results deselected nodeids")

        results = report.get("results")
        if not isinstance(results, list):
            ev.problem("l1 results rows are invalid")
            results = []
        rows_by_node: dict[str, list[int]] = {}
        for index, row in enumerate(results):
            if not isinstance(row, Mapping) or not isinstance(row.get("nodeid"), str):
                ev.problem("l1 results row is invalid")
                continue
            rows_by_node.setdefault(row["nodeid"], []).append(index)
        if any(nodeid not in collected for nodeid in rows_by_node):
            ev.problem("l1 results row was not collected")

        owned = [nodeid for nodeid in collected if _owned(nodeid, base)]
        outcomes: list[Any] = []
        for nodeid in owned:
            indices = rows_by_node.get(nodeid, [])
            if not indices:
                ev.problem("collected nodeid has no result row")
                outcomes.append(None)
                continue
            if len(indices) > 1:
                ev.problem("collected nodeid has duplicate result rows")
            index = indices[0]
            outcome = results[index].get("outcome")
            ev.case_results.append({
                "nodeid": nodeid,
                "source_ref": f"{case_id}/{RUNNER}/{RUN_INDEX}/{SOURCE_L1}#results[{index}]",
            })
            if outcome == "skipped":
                ev.problem(f"required case skipped: {token_label(case_id)}")
            elif outcome not in _VALID_OUTCOMES:
                ev.problem("result outcome is not passed or failed")
            if outcome == "failed":
                failed_indices.append(index)
            outcomes.append(outcome)

        complete = schema_ok and ev.finished and collected_ok and not foreign and deselected_ok
        if schema_ok and failed_indices:
            ev.verdict = "FAIL"
        elif complete and owned and all(outcome == "passed" for outcome in outcomes):
            ev.verdict = "PASS"
        # 可核對的 FAIL：報告完整、failed 列屬本案（release 複本與 identity 列由呼叫端再核對）。
        ev.product_fail = complete and bool(failed_indices)

    if not returned:
        return ev
    if timed_out is True:
        ev.problem("pytest timed out")
    elif timed_out is not False:
        ev.problem("pytest timeout state is invalid")
    rc_value = _strict_int(rc)
    if rc_value is None:
        ev.problem("pytest rc is invalid")
    if report is not None:
        if ev.exit_code is None:
            ev.problem("l1 results exit_code is invalid")
        elif rc_value is not None and rc_value != ev.exit_code:
            ev.problem("pytest rc differs from l1 results exit_code")
        if ev.verdict == "PASS" and (rc_value != 0 or ev.exit_code != 0):
            ev.problem("passed results with a nonzero exit code")
        if ev.verdict == "FAIL" and (rc_value != 1 or ev.exit_code != 1):
            ev.problem("failed results with an exit code other than 1")
    return ev


def _cli_observations(case_id: str, path: Path) -> list[dict[str, Any]]:
    """envelope 的 ``cli_observations``：與原始列一一對應，原樣搬移 argv／rc／stdout。"""
    try:
        raw = path.read_bytes() if path.is_file() and not path.is_symlink() else b""
    except OSError:
        raw = b""
    if not raw:
        return []
    lines = raw.split(b"\n")
    if raw.endswith(b"\n"):
        lines = lines[:-1]
    observations: list[dict[str, Any]] = []
    for line_number, line in enumerate(lines, start=1):
        entry: dict[str, Any] = {}
        try:
            value = json.loads(line.decode("utf-8"))
        except (UnicodeError, ValueError, RecursionError):
            value = None
        if isinstance(value, dict):
            for key in ("argv", "rc", "stdout"):
                if key in value:
                    entry[key] = value[key]
        entry["source_ref"] = f"{case_id}/{RUNNER}/{RUN_INDEX}/{SOURCE_CLI}#L{line_number}"
        observations.append(entry)
    return observations


def _is_pair_side(side: Any) -> bool:
    """baseline 側的 release manifest（載入時已凍結）宣告為 A 配對包（``stage == "ab-pair"``）時才做 P-15 清點。"""
    document = getattr(side, "manifest_doc", None)
    return (getattr(side, "role", None) == "baseline" and isinstance(document, Mapping)
            and (document.get("stage") == ab_pair_tree.STAGE or "ab_pair" in document))


def _pair_problem(side: Any, when: str) -> str | None:
    """A 配對包的 V-1～V-6 與標準函式庫樹雜湊重算（P-15）；通過回傳 ``None``，否則回傳只含受控字串的 note。

    錨點取自 A/B manifest 凍結的 ``side.release_manifest.sha256``（builder stdout 的 ``manifest_sha256``）；
    manifest 的雜湊由 ``verify_pair_bundle`` 以當下從磁碟讀到的位元組重算，不沿用載入時的值。
    """
    try:
        bundle = Path(side.bundle_dir)
        verdict = ab_pair_tree.verify_pair_bundle(bundle, anchor_sha256=side.release_manifest.sha256)
        if not verdict.ok:
            return f"A pair bundle inventory failed {when} the cases at {token_label(str(verdict.step))}"
        stdlib = ab_pair_tree.verify_stdlib_tree(bundle)
        if not stdlib.ok:
            return f"A pair bundle stdlib tree changed {when} the cases"
    except Exception as exc:
        return f"A pair bundle inventory could not run {when} the cases: {exception_label(exc)}"
    return None


def _ndjson_rows(path: Path) -> tuple[list[Any], bool]:
    """讀 harness 附加的 NDJSON；回傳（各列, 是否每列都是 JSON 物件）。

    壞掉的列以 ``None`` 留在原位，讓呼叫端看得到「有一筆讀不懂的紀錄」；檔案不存在等同零列，連結或讀不到不合格。
    """
    if not os.path.lexists(path):
        return [], True
    try:
        if path.is_symlink() or not path.is_file():
            return [], False
        raw = path.read_bytes()
    except OSError:
        return [], False
    rows: list[Any] = []
    for line in raw.splitlines():
        try:
            value = json.loads(line.decode("utf-8"))
        except (ValueError, RecursionError):
            value = None
        rows.append(value if isinstance(value, dict) else None)
    return rows, all(row is not None for row in rows)


def _source_files(run_path: Path) -> tuple[list[dict[str, str]], list[str]]:
    rows: list[dict[str, str]] = []
    missing: list[str] = []
    present = tuple(relative for relative in _OPTIONAL_SOURCE_FILES if os.path.lexists(run_path / relative))
    for relative in (*SOURCE_FILES, *present):
        path = run_path / relative
        try:
            if path.is_symlink() or not path.is_file():
                missing.append(relative)
                continue
            rows.append({"path": relative, "sha256": _sha256(path.read_bytes())})
        except OSError:
            missing.append(relative)
    return rows, missing


class _BlackboxRun:
    """單側 contract-blackbox 執行的共用狀態。"""

    def __init__(
        self,
        m: Any,
        side: Any,
        inst: Any,
        runner: Callable[..., Any],
        *,
        report_dir: Path,
        notes: list[str],
        identity: dict[str, Any],
        rc_values: list[int],
        guard_state: dict[str, Any],
        daemonless: frozenset[str] = frozenset(),
    ) -> None:
        self.m = m
        self.side = side
        self.inst = inst
        self.runner = runner
        self.report_dir = report_dir
        self.notes = notes
        self.identity = identity
        self.rc_values = rc_values
        self.guard_state = guard_state
        self.daemonless = daemonless
        self.product_fail = False
        self.finalized: set[Path] = set()
        self.repo_root = Path(m.repo_root).resolve()
        self.context_path = (Path(m.repo_root) / Path(m.candidate_context.path)).resolve()
        self.expected_context = {"sha256": m.candidate_context.sha256, "context": dict(m.candidate_context_doc)}
        self.case_map = {"path": m.case_list.path, "sha256": m.case_list.sha256}
        self.implementation = ""
        self.release_bytes = b""
        self.release_sha = ""
        self.artifacts: dict[str, Any] = {}

    def set_release(self, data: bytes, document: Mapping[str, Any]) -> None:
        self.release_bytes = data
        self.release_sha = _sha256(data)
        self.artifacts = _envelope_artifacts(document, self.release_sha)
        self.implementation = str(_nested(document, "components", "daemon", "implementation"))

    def _release_copy_intact(self, run_path: Path) -> bool:
        path = run_path / SOURCE_RELEASE
        try:
            return not path.is_symlink() and path.is_file() and _sha256(path.read_bytes()) == self.release_sha
        except OSError:
            return False

    def _collect_source_builds(self, run_path: Path) -> tuple[list[Any], str | None]:
        """S-G：把 fixture 的建置紀錄收成 ``source/source-build.json``；回傳（各列, 受控 note 或 ``None``）。

        各欄位的核對屬比較器（DP-12）與 ``verify_run_identity``；這裡只確認每列都是 JSON 物件，否則不產生收成檔。
        """
        builds, intact = _ndjson_rows(run_path / SOURCE_BUILD_LOG)
        if not intact:
            return builds, "source build log is invalid"
        if builds:
            try:
                _write_new_json(run_path / SOURCE_BUILD, {"schema_version": SOURCE_BUILD_SCHEMA, "bundles": builds})
            except OSError as exc:
                return builds, f"cannot write source build evidence: {exception_label(exc)}"
        return builds, None

    def _identity_row(self, case_id: str, report: Mapping[str, Any], daemons: list[Any],
                      source_builds: list[Any]) -> dict[str, Any]:
        """T5B 視圖：artifacts 取自報告 ``deployed_content.start`` 的量測（U12）；daemon implementation 取自受測
        daemon 行程的實測分類（ID-3），分不出來時為 ``None``。
        """
        deployed = report.get("deployed_content")
        start = _nested(deployed, "start")
        start = start if isinstance(start, Mapping) else {}
        row = {
            "case_id": case_id,
            "runner": RUNNER,
            "run_index": str(RUN_INDEX),
            "artifacts": {
                "cli": {"sha256": start.get("cli_sha256")},
                "daemon": {"implementation": measured_implementation(self.side, under_test_rows(daemons)),
                           "sha256": start.get("daemon_sha256")},
                "release_manifest_sha256": start.get("release_manifest_sha256"),
            },
            "daemon_identity": daemons,
            "source_builds": source_builds,
            "deployed_content": deployed,
            "stage3_context": report.get("stage3_context"),
        }
        if case_id in self.daemonless and not daemons:
            # ID-4：凍結處置標 daemonless 且身分檔零列：註記在案結果，讓報告看得出為何沒有身分列；有列時不註記。
            row["daemonless"] = True
        return row

    def finalize(
        self,
        case_id: str,
        nodeid: str,
        run_path: Path,
        *,
        returned: bool,
        rc: Any,
        timed_out: Any,
        failure: str | None,
    ) -> None:
        """寫出 invariant 證據與 envelope，並把本案判定併入 notes／identity。

        ``failure`` 為受控階段字串（例如啟動失敗），此時只記該階段，不再逐項列出缺檔。
        """
        if run_path in self.finalized:
            return
        self.finalized.add(run_path)
        problems: list[str] = []
        try:
            evaluation = _evaluate(case_id, run_path / SOURCE_L1, nodeid, rc=rc, timed_out=timed_out,
                                   returned=returned)
        except Exception as exc:
            evaluation = _Evaluation()
            problems.append(f"contract-blackbox result inspection failed: {exception_label(exc)}")
        if failure is None:
            problems[:0] = evaluation.problems

        release_ok = self._release_copy_intact(run_path)
        if not release_ok and failure is None:
            problems.append("release manifest copy changed during the case")
        try:
            _write_new_json(run_path / SOURCE_INVARIANTS, {"schema_version": INVARIANT_SCHEMA, "invariants": []})
        except OSError as exc:
            problems.append(f"cannot write invariant evidence: {exception_label(exc)}")
        daemons, intact = _ndjson_rows(run_path / SOURCE_DAEMON_ID)
        if not intact:
            problems.append("daemon identity evidence is invalid")
        source_builds, build_problem = self._collect_source_builds(run_path)
        if build_problem is not None:
            problems.append(build_problem)
        source_rows, missing = _source_files(run_path)
        if failure is None:
            problems.extend(f"source file missing: {relative}" for relative in missing)

        report = evaluation.report
        if report is not None:
            row = self._identity_row(case_id, report, daemons, source_builds)
            self.identity["runs"].append(row)
            self.identity["deployed_content"].append(row["deployed_content"])
            self.identity["stage3_context"].append(row["stage3_context"])
            context = report.get("stage3_context")
            if failure is None:
                if context is None:
                    problems.append("run context missing")
                elif context != self.expected_context:
                    problems.append("run context mismatch")

        completed = (
            returned and failure is None and timed_out is False and report is not None
            and evaluation.finished and evaluation.exit_code is not None
        )
        if completed:
            completion: dict[str, Any] = {"status": "completed", "finished": True, "exit_code": evaluation.exit_code}
        else:
            completion = {
                "status": "incomplete",
                "finished": bool(report is not None and evaluation.finished),
                "exit_code": evaluation.exit_code,
            }
        if evaluation.verdict == "FAIL":
            reason = "contract-blackbox case reported failed results"
        elif failure is not None:
            reason = failure
        elif problems:
            reason = problems[0]
        else:
            reason = "contract-blackbox case passed"
        envelope = {
            "schema_version": ENVELOPE_SCHEMA,
            "case_id": case_id,
            "runner": RUNNER,
            "run_index": RUN_INDEX,
            "completion": completion,
            "artifacts": self.artifacts,
            "verdict": evaluation.verdict,
            "reason": reason,
            "invariants": [],
            "cli_observations": _cli_observations(case_id, run_path / SOURCE_CLI),
            "source_files": source_rows,
            "case_results": evaluation.case_results,
            "case_map": self.case_map,
        }
        try:
            _write_new_json(run_path / ENVELOPE, envelope)
        except OSError as exc:
            problems.append(f"cannot write runner observation: {exception_label(exc)}")

        for detail in problems:
            _note(self.notes, case_id, detail)
        if failure is None and evaluation.product_fail and release_ok and report is not None:
            self.product_fail = True
            self.guard_state["product_fail"] = True

    def write_not_applicable(self, case_id: str, code: str, disposition_sha256: str) -> None:
        """DP-6、DP-10：處置規定本側不跑的案不啟動 pytest，run 目錄只寫 v2 NOT_APPLICABLE 紀錄這一個檔。

        不寫 ``source/``、不產生身分列、rc 或 notes；寫入失敗才記受控 note（整側 INFRA）。
        """
        run_path = self.report_dir / case_id / RUNNER / str(RUN_INDEX)
        if (run_path.parent.parent.is_symlink() or run_path.parent.is_symlink()
                or os.path.lexists(run_path)):
            _note(self.notes, case_id, "run directory already exists or is a link")
            return
        record = _disposition.na_record(case_id, runner=RUNNER, disposition=code,
                                        disposition_sha256=disposition_sha256)
        try:
            run_path.mkdir(parents=True)
            _write_new_json(run_path / ENVELOPE, record)
        except OSError as exc:
            _note(self.notes, case_id, f"cannot write not-applicable record: {exception_label(exc)}")

    def run_case(self, case_id: str, nodeid: str, remaining: float) -> tuple[str | None, float | None]:
        """執行單案；回傳 (停止後續案例的 note 或 None, 子程序 elapsed 或 None)。"""
        run_path = self.report_dir / case_id / RUNNER / str(RUN_INDEX)
        if (run_path.parent.parent.is_symlink() or run_path.parent.is_symlink()
                or os.path.lexists(run_path)):
            _note(self.notes, case_id, "run directory already exists or is a link")
            return None, 0.0
        source = run_path / "source"
        try:
            try:
                source.mkdir(parents=True)
                with open(run_path / SOURCE_RELEASE, "xb") as handle:
                    handle.write(self.release_bytes)
                # ID-4：先建空檔；harness 沒寫任何列時就是零列，由 verify_run_identity 逐案點名。
                with open(run_path / SOURCE_DAEMON_ID, "xb"):
                    pass
            except OSError as exc:
                _note(self.notes, case_id, f"cannot prepare run directory: {exception_label(exc)}")
                if run_path.is_dir() and not run_path.is_symlink():
                    self.finalize(case_id, nodeid, run_path, returned=False, rc=None, timed_out=None,
                                  failure="run directory preparation failed")
                return None, 0.0

            # N1a：每案一個獨立的 pytest basetemp（系統暫存目錄下的短路徑，不在報告目錄內；A、B 兩側各自不同），
            # 登記為 roots 檔的 ``basetemp`` 根；案例結束後移除。
            try:
                basetemp = os.path.realpath(tempfile.mkdtemp(prefix="sw3bt-"))
            except OSError as exc:
                _note(self.notes, case_id, f"cannot prepare pytest basetemp: {exception_label(exc)}")
                self.finalize(case_id, nodeid, run_path, returned=False, rc=None, timed_out=None,
                              failure="pytest basetemp preparation failed")
                return None, 0.0
            argv = [
                sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider",
                "--junitxml", str(run_path / SOURCE_JUNIT),
                "--basetemp", basetemp,
                nodeid,
            ]
            child_env = dict(self.inst.env)
            child_env[CONTEXT_ENV] = str(self.context_path)
            child_env[REPORT_ENV] = str(run_path / SOURCE_L1)
            child_env[CLI_LOG_ENV] = str(run_path / SOURCE_CLI)
            child_env[ROOTS_ENV] = str(run_path / SOURCE_ROOTS)
            child_env["PYTHONDONTWRITEBYTECODE"] = "1"
            child_env[DAEMON_ID_LOG_ENV] = str(run_path / SOURCE_DAEMON_ID)
            child_env[SOURCE_BUILD_LOG_ENV] = str(run_path / SOURCE_BUILD_LOG)
            child_env[SIDE_ROLE_ENV] = str(self.side.role)
            child_env[DAEMON_IMPLEMENTATION_ENV] = self.implementation
            child_env.pop(DAEMON_ROLE_ENV, None)
            # 依 manifest 角色判斷（A、B 的 label 都以 rust 開頭，不能用 label）；B 側不放寬，一律移除這個變數。
            if self.side.role == "baseline":
                child_env[PAIR_MANIFEST_ENV] = str(Path(self.side.bundle_dir) / "release-manifest.json")
            else:
                child_env.pop(PAIR_MANIFEST_ENV, None)
            try:
                result = self.runner(argv, env=child_env, timeout=remaining, cwd=self.repo_root)
            except (KeyboardInterrupt, SystemExit):
                raise
            except Exception as exc:
                _note(self.notes, case_id, f"contract-blackbox launch failed: {exception_label(exc)}")
                self.finalize(case_id, nodeid, run_path, returned=False, rc=None, timed_out=None,
                              failure="contract-blackbox launch failed")
                return "case not run after contract-blackbox launch failure", None
            finally:
                shutil.rmtree(basetemp, ignore_errors=True)

            rc = getattr(result, "rc", None)
            timed_out = getattr(result, "timed_out", None)
            if _strict_int(rc) is not None:
                self.rc_values.append(rc)
                self.guard_state["rc"] = _aggregate_rc(self.rc_values)
            self.finalize(case_id, nodeid, run_path, returned=True, rc=rc, timed_out=timed_out, failure=None)
            elapsed = _elapsed_value(getattr(result, "elapsed_s", None))
            if elapsed is None:
                _note(self.notes, case_id, "pytest elapsed time is invalid")
                return "case not run because elapsed time is unknown", None
            if timed_out is True:
                return "case not run after contract-blackbox timeout", elapsed
            return None, elapsed
        except (KeyboardInterrupt, SystemExit):
            # 中斷往外拋；已建立的 run 目錄保留並盡力寫出 envelope（completion 照實為 incomplete）。
            try:
                if run_path.is_dir() and not run_path.is_symlink():
                    self.finalize(case_id, nodeid, run_path, returned=False, rc=None, timed_out=None,
                                  failure="contract-blackbox interrupted")
            except Exception:
                pass
            raise


def _run_impl(
    m: Any,
    side: Any,
    inst: Any,
    *,
    run: Callable[..., Any],
    probe: Any,
    case_ids: Sequence[str],
    not_before: int | None,
    clock: Callable[[], float],
    started_at: float | None,
    guard_state: dict[str, Any],
) -> SuiteRun:
    report_dir = Path(inst.report_dir).resolve()
    case_ids = tuple(case_ids)
    label = _ids(case_ids)
    notes: list[str] = []
    audit_notes: list[str] = []
    rc_values: list[int] = []
    identity: dict[str, Any] = {"runs": [], "deployed_content": [], "stage3_context": [], "evidence_layer": "L1.5"}
    guard_state.update(report_dir=report_dir, notes=notes, identity=identity, product_fail=False,
                       case_ids=case_ids, rc=None)

    def infra(note: str) -> SuiteRun:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, (note,))

    if m.candidate_context is None or m.candidate_context_doc is None:
        return infra(f"run context unavailable (cases: {label})")
    if m.platform != "linux":
        return infra(f"unsupported contract-blackbox platform in 5B-2: {m.platform} ({label})")
    budget = _suite_budget(getattr(m.suite, "timeout_s", None))
    if budget is None:
        return infra(f"suite timeout budget is invalid ({label})")
    # U6：extra_args 屬 func-test，不轉給 pytest；非法 token 在任何呼叫前使整側 INFRA（只記位置，不記內容）。
    for index, token in enumerate(m.suite.extra_args):
        if token not in _ALLOWED_EXTRA_ARGS:
            return infra(f"unsupported contract-blackbox extra argument: extra_args[{index}] ({label})")
    missing = _missing_frozen_code(m)
    if missing:
        return infra(f"contract-blackbox test code is not frozen: {', '.join(missing)} ({label})")
    # design-newwork §4.1 第 3 點：規則檔以單檔項目凍結；缺少、雜湊不符或形狀不合時整側 INFRA，不啟動任何 pytest。
    rules_problem = _frozen_rules_problem(m)
    if rules_problem is not None:
        return infra(f"{rules_problem} ({label})")
    # S-I：非預設執行地點的環境佐證；缺漏或與宣告不符時整側 INFRA，不啟動任何 pytest。
    environment, environment_problem = execution_environment(m)
    if environment_problem is not None:
        return infra(f"{environment_problem} ({label})")
    if environment is not None:
        identity["execution_environment"] = environment
    # DP-10：處置在 A 配對包清點、release 載入與任何 pytest 之前決定；角色依 manifest（baseline／candidate）。
    loaded_plan = _side_plan(m, side)
    if isinstance(loaded_plan, str):
        return infra(f"{loaded_plan} ({label})")
    plan = None if loaded_plan is None else loaded_plan[1]
    unknown: frozenset[str] = frozenset()
    if plan is not None:
        known = {*plan.run_ids, *plan.na_rows, *plan.not_in_segment}
        unknown = frozenset(case_id for case_id in case_ids if case_id not in known)
        # 不在處置子集的案留在迴圈裡，由 case 列檢查記 note；列合法者在任何 pytest 前整側 INFRA（見下）。
        run_cases = tuple(case_id for case_id in case_ids
                          if case_id not in plan.na_rows and case_id not in plan.not_in_segment)
        na_cases = tuple(case_id for case_id in case_ids if case_id in plan.na_rows)
    else:
        run_cases = case_ids
        na_cases = ()
    started =_clock_value(clock) if started_at is None else _finite_clock_value(started_at)
    if started is None:
        return infra(f"suite timeout clock is invalid ({label})")
    deadline = started + budget
    if not math.isfinite(deadline):
        return infra(f"suite timeout clock is invalid ({label})")
    # N2／P-15：A 配對包在啟動 A daemon 前先清點（V-1～V-6＋標準函式庫樹雜湊）；不符整側 INFRA、不啟動 pytest。
    # 必須在 _load_release 之前：manifest 在載入後被改寫時，要由清點停在 V-2，而不是只得到雜湊不符的泛用訊息。
    pair_side = _is_pair_side(side)
    if pair_side:
        problem = _pair_problem(side, "before")
        if problem is not None:
            return infra(f"{problem} ({label})")
    release = _load_release(m, side)
    if isinstance(release, str):
        return infra(f"{release} ({label})")
    try:
        case_rows = _read_case_rows(m)
    except Exception as exc:
        return infra(f"cannot load frozen cases: {exception_label(exc)} ({label})")
    undisposed = [case_id for case_id in case_ids if case_id in unknown
                  and isinstance(case_rows.get(case_id), Mapping) and case_rows[case_id].get("suite") == _SUITE]
    if undisposed:
        return infra(f"case has no disposition row: {_ids(undisposed)}")

    blackbox = _BlackboxRun(m, side, inst, run, report_dir=report_dir, notes=notes, identity=identity,
                            rc_values=rc_values, guard_state=guard_state,
                            daemonless=frozenset() if loaded_plan is None else _daemonless_in(*loaded_plan))
    blackbox.set_release(*release)

    # DP-10：處置規定本側不跑的案先寫 NA 紀錄（不選節點、不啟動 pytest、不耗用 suite 期限、不影響 suite 狀態）；
    # 登記在其他地點的案在本段什麼都不寫。
    for case_id in na_cases:
        row = case_rows.get(case_id)
        if row is None or row.get("suite") != _SUITE:
            _note(notes, case_id, "case is not a contract-blackbox suite")
            continue
        blackbox.write_not_applicable(case_id, plan.na_rows[case_id], plan.disposition_sha256)

    elapsed_s = 0.0
    for index, case_id in enumerate(run_cases):
        remaining = _remaining_timeout(budget, elapsed_s, deadline, clock)
        if not math.isfinite(remaining) or remaining <= 0:
            detail = ("case not run after suite timeout" if math.isfinite(remaining)
                      else "case not run: suite timeout clock is invalid")
            for skipped in run_cases[index:]:
                _note(notes, skipped, detail)
            break
        row = case_rows.get(case_id)
        if row is None or row.get("suite") != _SUITE or case_id in unknown:
            _note(notes, case_id, "case is not a contract-blackbox suite")
            continue
        nodeid = _case_nodeid(blackbox.repo_root, row)
        if nodeid is None:
            _note(notes, case_id, "source_ref is not a contract-blackbox nodeid")
            continue
        stop, elapsed = blackbox.run_case(case_id, nodeid, remaining)
        if elapsed is not None:
            elapsed_s += elapsed
            if elapsed_s > budget:
                _note(notes, case_id, "suite timeout")
        if stop is not None:
            for skipped in run_cases[index + 1:]:
                _note(notes, skipped, stop)
            break

    if pair_side:
        problem = _pair_problem(side, "after")
        if problem is not None:
            notes.append(f"{problem} (cases: {label})")

    match_paths = release_match_paths(m, side)
    # 2026-12-23 編排者裁決：映像檢查結果交給掃描；沒有確認時 setuid 執行中的程序不得排除。
    scan = release_check.settled_exe_scan(
        probe, match_paths, not_before=not_before,
        image_checked=release_check.launch_images_verified(match_paths),
    )
    if scan is None:
        notes.append(f"leaked daemon unknown (cases: {label})")
    else:
        leaked = tuple(pid for pid in scan.pids if pid != os.getpid())
        if leaked:
            notes.append(f"leaked daemon: {leaked!r} (cases: {label})")
        audit_notes.extend(
            f"leaked daemon scan excluded: pid={item.pid} comm={name_label(item.comm)} starttime={item.starttime}"
            f"{release_check.excluded_audit_suffix(item)}"
            for item in scan.excluded
        )

    last = case_ids[-1] if case_ids else "suite"
    finished_at = _clock_value(clock)
    if finished_at is None:
        _note(notes, last, "suite timeout clock is invalid")
    elif finished_at > deadline:
        _note(notes, last, "suite timeout")

    rc_result = _aggregate_rc(rc_values)
    guard_state["rc"] = rc_result
    if blackbox.product_fail:
        status = "FAIL"
    elif notes:
        status = "INFRA_ERROR"
    else:
        status = "PASS"
    return SuiteRun(status, rc_result, report_dir, identity, tuple(dict.fromkeys((*notes, *audit_notes))))


def run(
    m: Any,
    side: Any,
    inst: Any,
    *,
    run: Callable[..., Any],
    spawn: Callable[..., Any] | None,
    now: Callable[[], str] | None,
    probe: Any,
    case_ids: Sequence[str],
    not_before: int | None = None,
    clock: Callable[[], float] = time.monotonic,
    started_at: float | None = None,
) -> SuiteRun:
    """執行 contract-blackbox；一般例外收斂為受控 note，已核對的產品 FAIL 不降級。"""
    del spawn, now
    guard_state: dict[str, Any] = {}
    try:
        return _run_impl(m, side, inst, run=run, probe=probe, case_ids=case_ids, not_before=not_before,
                         clock=clock, started_at=started_at, guard_state=guard_state)
    except (KeyboardInterrupt, SystemExit):
        raise
    except Exception as exc:
        report_dir = guard_state.get("report_dir")
        if not isinstance(report_dir, Path):
            try:
                report_dir = Path(inst.report_dir).resolve()
            except Exception:
                report_dir = Path.cwd()
        notes = guard_state.get("notes")
        if not isinstance(notes, list):
            notes = []
        case_ids_value = guard_state.get("case_ids", tuple(case_ids))
        case_id = case_ids_value[-1] if case_ids_value else "suite"
        _note(notes, str(case_id), f"contract-blackbox run: {exception_label(exc)}")
        identity = guard_state.get("identity")
        if not isinstance(identity, Mapping):
            identity = {"runs": [], "deployed_content": [], "stage3_context": [], "evidence_layer": "L1.5"}
        status = "FAIL" if guard_state.get("product_fail") is True else "INFRA_ERROR"
        return SuiteRun(status, guard_state.get("rc"), report_dir, identity, tuple(dict.fromkeys(notes)))


__all__ = ["FROZEN_TEST_FILES", "FROZEN_TEST_TREES", "NOT_APPLICABLE", "RULES_FILE", "RUNNER", "SOURCE_FILES",
           "not_applicable_cases", "run", "source_built_daemon_cases"]
