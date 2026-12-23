"""L1.5 func-test adapter，逐案保存原始報告並核對收尾證據。

處置（Stage 3 機制設計 r4 DP-10、EL-6）：處置只取自 ``m.tools`` 以單檔項目凍結的
``contracts/stage3_case_disposition.yaml``（經 ``tools.stage3.disposition`` 讀出），在任何 func-test 子行程之前
以 manifest 的出口、平台、side 角色與 ``execution_location`` 決定本側本段交給 func-test 的案。不交給引擎的（側, 案）
不選情境、不啟動 func-test（也就不啟動 daemon），在 EL-1 只寫 ``<case>/bridge/1/runner-observation.json`` 的 v2 NA
紀錄；登記在其他地點的案在本段什麼都不寫；兩者都不產生 notes、rc、身分列。處置檔凍結了但無法確立時整側 INFRA、
不啟動任何子行程；``m.tools`` 沒有凍結處置檔時不套任何處置（每案照常執行）。

release manifest 副本（Stage 3 機制設計 r5 BR-R1）：每次 func-test 子行程結束後（含逾時、啟動失敗與中斷），把本側凍結的
release manifest 原位元組寫進該案每個 ``bridge/<n>/release-manifest.json``，供比較器核對身分（BR-R2、BR-I1）。
「可核對的 PASS／FAIL」規則在 ``tools.stage3.functest_evidence``，與比較器共用（BR-A1）。

daemon 行程身分（ID-3、BR-I2）：身分列的 ``artifacts.daemon.implementation`` 是 ``deployed_content.daemon_live`` 的實測
分類；func-test 依 argv 自報的標籤只留在 run 目錄的 ``manifest.json``。非預設執行地點的環境佐證（S-I）在任何子行程
之前核對，缺漏或不符時整側 INFRA。
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import sys
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, Callable

import yaml

from tools.stage3 import disposition as _disposition
from tools.stage3 import release_check
from tools.stage3.functest_evidence import REPORT_NAME as _REPORT_NAME
from tools.stage3.functest_evidence import json_object as _json_object
from tools.stage3.functest_evidence import result_run_is_verifiable as _result_run_is_verifiable
from tools.stage3.safe_text import exception_label, name_label, option_label, token_label, value_label
from . import (SuiteRun, _finite_clock_value, _nested, _suite_budget, execution_environment, measured_implementation,
               release_match_paths, under_test_rows)


_BRIDGE_SUITES = frozenset({"func-test", "l15-scenario"})
_FUNCTEST_VERDICTS = frozenset({"PASS", "FAIL", "SKIP", "INSUFFICIENT_EVIDENCE"})
_RUN_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
_RUNNER = "bridge"
_NA_RUN_INDEX = "1"
_RELEASE_COPY = "release-manifest.json"


def _side_plan(m: Any, side: Any) -> _disposition.ExecutionPlan | None | str:
    """DP-10：本側在本段的執行計畫；未凍結處置檔時回傳 ``None``，無法確立時回傳受控 note。"""
    try:
        table = _disposition.load_frozen(m)
        if table is None:
            return None
        return _disposition.plan_for_manifest(m, side, table)
    except Exception as exc:  # noqa: BLE001 — 任何讀取／解析失敗都收斂為受控 note
        return f"case disposition unavailable: {exception_label(exc)}"


def _write_not_applicable(report_dir: Path, case_id: str, code: str, disposition_sha256: str,
                          notes: list[str]) -> None:
    """DP-6：run 目錄只寫 v2 NOT_APPLICABLE 紀錄這一個檔；目錄已存在或為連結、寫入失敗時記受控 note。"""
    run_path = report_dir / case_id / _RUNNER / _NA_RUN_INDEX
    if (run_path.parent.parent.is_symlink() or run_path.parent.is_symlink()
            or os.path.lexists(run_path)):
        _note_case(notes, case_id, "run directory already exists or is a link")
        return
    record = _disposition.na_record(case_id, runner=_RUNNER, disposition=code,
                                    disposition_sha256=disposition_sha256)
    data = (json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    try:
        run_path.mkdir(parents=True)
        with open(run_path / "runner-observation.json", "xb") as handle:
            handle.write(data)
    except OSError as exc:
        _note_case(notes, case_id, f"cannot write not-applicable record: {exception_label(exc)}")


def _note_case(notes: list[str], case_id: str, detail: str) -> None:
    notes.append(f"{token_label(case_id)}: {detail}")


def _ids(case_ids: Sequence[str]) -> str:
    """回傳文字中的案例清單；每個 id 都過 ``token_label``。"""
    return ", ".join(token_label(value) for value in case_ids)


def _clock_value(clock: Callable[[], float]) -> float | None:
    try:
        return _finite_clock_value(clock())
    except Exception:
        return None


def _elapsed_value(value: Any) -> float | None:
    """安全轉換子程序 elapsed；bool、非數值、溢位、非有限及負值皆無效。"""
    converted = _finite_clock_value(value)
    return converted if converted is not None and converted >= 0 else None


def _remaining_timeout(
    budget_s: float,
    elapsed_s: float,
    deadline: float,
    clock: Callable[[], float],
) -> float:
    now = _clock_value(clock)
    if now is None:
        return math.nan
    return min(budget_s - elapsed_s, deadline - now)


def _save_root_report(report_dir: Path, case_id: str) -> Path | None:
    source = report_dir / _REPORT_NAME
    if not source.is_file():
        return None
    destination = report_dir / case_id / _REPORT_NAME
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise FileExistsError(f"per-case func-test report already exists: {case_id}")
    source.replace(destination)
    return destination


def _release_bytes(m: Any, side: Any) -> bytes:
    """本側凍結 release manifest 的原位元組；讀取當下再核對一次凍結的 SHA。"""
    path = Path(side.release_manifest.path)
    data = (path if path.is_absolute() else Path(m.repo_root) / path).read_bytes()
    if hashlib.sha256(data).hexdigest() != side.release_manifest.sha256:
        raise ValueError("frozen release manifest changed")
    return data


def _write_release_copies(m: Any, side: Any, report_dir: Path, case_id: str, notes: list[str]) -> None:
    """BR-R1：為該案每個 run 目錄寫入 release manifest 副本；不覆寫既有檔（含連結），失敗只記受控 note。

    run 目錄的列舉規則沿用 ``_run_directories``；它的診斷在這裡丟掉，``_case_verdict`` 會以同一規則再記一次。
    """
    try:
        directories = _run_directories(report_dir, case_id, [])
        data = _release_bytes(m, side) if directories else b""
        for run_dir in directories:
            with open(run_dir / _RELEASE_COPY, "xb") as handle:
                handle.write(data)
    except Exception as exc:  # noqa: BLE001 — 讀取、核對或寫入失敗都收斂為受控 note
        _note_case(notes, case_id, f"cannot write release manifest copy: {exception_label(exc)}")


def _source_files(run_dir: Path, case_id: str, notes: list[str]) -> list[dict[str, str]]:
    """BR-R1：adapter 自己寫進 run 目錄的來源檔與 SHA（目前只有 release manifest 副本）。"""
    try:
        digest = hashlib.sha256((run_dir / _RELEASE_COPY).read_bytes()).hexdigest()
    except OSError as exc:
        _note_case(notes, case_id, f"release manifest copy unavailable: {exception_label(exc)}")
        return []
    return [{"path": _RELEASE_COPY, "sha256": digest}]


def _case_verdict(
    report_path: Path | None,
    *,
    case_id: str,
    rc: Any,
    timed_out: Any,
    notes: list[str],
) -> tuple[bool, bool]:
    """回傳 (可核對的產品 FAIL, 有 INFRA)，統一處理報告、runner 與逾時狀態。"""
    product_fail = False
    try:
        report = _json_object(report_path) if report_path is not None else None
        if report is None:
            _note_case(notes, case_id, "func-test report missing or invalid")
            return False, True
        results = report.get("results")
        if not isinstance(results, list) or not results:
            _note_case(notes, case_id, "func-test report incomplete or contains a different case set")
            return False, True
        malformed_results = any(not isinstance(item, Mapping) for item in results)
        if malformed_results:
            _note_case(notes, case_id, "func-test report incomplete or contains a different case set")
        infra = malformed_results
        results = [item for item in results if isinstance(item, Mapping)]
        if not results:
            return False, True

        # 先將每筆 verdict 收斂為合法字串或 None；後續不得再操作未驗證值。
        verdicts: list[str | None] = []
        for item in results:
            verdict = item.get("verdict")
            if isinstance(verdict, str) and verdict in _FUNCTEST_VERDICTS:
                verdicts.append(verdict)
            else:
                verdicts.append(None)
                _note_case(notes, case_id, "func-test result has an invalid verdict")
                infra = True

        if any(item.get("case_id") != case_id for item in results):
            _note_case(notes, case_id, "func-test report incomplete or contains a different case set")
            infra = True
        if report.get("complete") is not True:
            _note_case(notes, case_id, "func-test report incomplete")
            infra = True

        report_dir = report_path.parent.parent.resolve() if report_path is not None else Path.cwd()
        run_directories = _run_directories(report_dir, case_id, notes)
        actual_indexes = {path.name: path for path in run_directories}
        referenced_indexes: list[int] = []
        for item, verdict in zip(results, verdicts):
            run_index = item.get("run_index")
            if isinstance(run_index, int) and not isinstance(run_index, bool) and run_index >= 0:
                referenced_indexes.append(run_index)
            if verdict not in {"PASS", "FAIL"}:
                continue
            valid = _result_run_is_verifiable(
                report_dir, case_id, item, run_directories=actual_indexes,
            )
            if not valid:
                detail = "func-test FAIL evidence is not verifiable" if verdict == "FAIL" else (
                    "func-test PASS evidence is not verifiable"
                )
                _note_case(notes, case_id, detail)
                infra = True
                continue
            if verdict == "FAIL":
                product_fail = True

        if report.get("complete") is True:
            duplicated = len(referenced_indexes) != len(set(referenced_indexes))
            expected_indexes = {str(value) for value in referenced_indexes}
            actual_run_indexes = set(actual_indexes)
            if duplicated or expected_indexes != actual_run_indexes or len(referenced_indexes) != len(results):
                _note_case(notes, case_id, "func-test results do not map one-to-one to bridge runs")
                infra = True

        if "SKIP" in verdicts:
            _note_case(notes, case_id, f"required case skipped: {token_label(case_id)}")
            infra = True
        if "INSUFFICIENT_EVIDENCE" in verdicts:
            _note_case(notes, case_id, "func-test reported INSUFFICIENT_EVIDENCE")
            infra = True

        if isinstance(rc, bool) or not isinstance(rc, int) or rc not in {0, 1}:
            _note_case(notes, case_id, f"func-test rc is outside {{0, 1}}: {value_label(rc)}")
            infra = True
        elif product_fail:
            # 可核對的 FAIL 由 suite 保全；rc=0 或 1 都不會抹除它。
            pass
        elif all(value == "PASS" for value in verdicts) and rc != 0:
            _note_case(notes, case_id, f"func-test rc/report mismatch: PASS with rc={rc}")
            infra = True

        if timed_out is True:
            _note_case(notes, case_id, "func-test timed out")
            infra = True
        elif timed_out is not False:
            _note_case(notes, case_id, f"func-test timeout state is invalid: {value_label(timed_out)}")
            infra = True
        if not product_fail and not all(value == "PASS" for value in verdicts):
            infra = True
        return product_fail, infra
    except Exception as exc:
        # 逐筆掃描的後續例外不得遺失先前已核對的產品 FAIL。
        _note_case(notes, case_id, f"func-test result inspection failed: {exception_label(exc)}")
        return product_fail, True


def _case_reboot_count(repo_root: Path, case_id: str, rows: Mapping[str, Mapping[str, Any]]) -> int:
    row = rows[case_id]
    source_ref = row.get("source_ref")
    if not isinstance(source_ref, str) or not source_ref:
        raise ValueError(f"{case_id}: source_ref is missing")
    source = Path(source_ref)
    if source.is_absolute():
        candidate = source.resolve()
    else:
        candidate = (repo_root / source).resolve()
    try:
        candidate.relative_to(repo_root.resolve())
    except (OSError, ValueError) as exc:
        raise ValueError(f"{case_id}: source_ref escapes repo_root") from exc
    if candidate.suffix.casefold() not in {".yaml", ".yml"}:
        raise ValueError(f"{case_id}: source_ref is not a YAML file")
    try:
        document = yaml.safe_load(candidate.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, yaml.YAMLError, RecursionError) as exc:
        raise ValueError(f"{case_id}: cannot read scenario YAML: {type(exc).__name__}: {exc}") from exc

    count = 0
    active: set[int] = set()

    def walk(value: Any) -> None:
        nonlocal count
        if isinstance(value, Mapping):
            marker = id(value)
            if marker in active:
                return
            active.add(marker)
            if value.get("action") == "dut_control" and value.get("action_name") == "logical_reboot":
                count += 1
            for child in value.values():
                walk(child)
            active.remove(marker)
        elif isinstance(value, (list, tuple)):
            marker = id(value)
            if marker in active:
                return
            active.add(marker)
            for child in value:
                walk(child)
            active.remove(marker)

    walk(document)
    return count


def _run_directories(report_dir: Path, case_id: str, notes: list[str]) -> list[Path]:
    """以唯一列舉規則讀取 bridge run，並拒絕連結、非正規名稱與非目錄項目。"""
    report_dir = Path(report_dir).resolve()
    case_path = report_dir / case_id
    bridge_root = case_path / "bridge"
    if case_path.is_symlink():
        _note_case(notes, case_id, "case evidence directory is a symlink")
        return []
    if bridge_root.is_symlink():
        _note_case(notes, case_id, "bridge evidence directory is a symlink")
        return []
    try:
        entries = sorted(bridge_root.iterdir(), key=lambda path: path.name)
    except FileNotFoundError:
        entries = []
    except OSError as exc:
        _note_case(notes, case_id, f"cannot enumerate bridge runs: {exception_label(exc)}")
        return []

    directories: list[Path] = []
    for path in entries:
        if path.is_symlink():
            _note_case(notes, case_id, f"bridge run entry is a symlink: {token_label(path.name)}")
            continue
        if re.fullmatch(r"(?:0|[1-9][0-9]*)", path.name) is None:
            _note_case(notes, case_id, f"bridge run entry has a non-canonical name: {token_label(path.name)}")
            continue
        if not path.is_dir():
            _note_case(notes, case_id, f"bridge run entry is not a directory: {token_label(path.name)}")
            continue
        directories.append(path)
    if not directories:
        _note_case(notes, case_id, "missing bridge run evidence")
    return directories


def _verify_generation(run_dir: Path, case_id: str, reboot_count: int, notes: list[str]) -> None:
    wire_path = run_dir / "wire.ndjson"
    try:
        lines = wire_path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError) as exc:
        _note_case(notes, case_id, f"wire evidence unavailable: {exception_label(exc)}")
        return
    generations: list[int] = []
    for line_number, line in enumerate(lines, start=1):
        if not line:
            _note_case(notes, case_id, f"wire evidence has an empty row at {line_number}")
            continue
        try:
            record = json.loads(line)
        except (ValueError, RecursionError):
            _note_case(notes, case_id, f"wire evidence has invalid JSON at {line_number}")
            continue
        if not isinstance(record, Mapping) or "dut_generation" not in record:
            continue
        value = record.get("dut_generation")
        if isinstance(value, bool) or not isinstance(value, int):
            _note_case(notes, case_id, f"wire dut_generation is invalid at {line_number}")
            continue
        generations.append(value)
    if not generations:
        _note_case(notes, case_id, "wire has no dut_generation")
        return
    if generations[0] != 1 or min(generations) < 1 or max(generations) > 1 + reboot_count:
        _note_case(notes, case_id, f"wire dut_generation is outside the allowed sequence: {generations!r}")


def _expected_context(m: Any) -> dict[str, Any] | None:
    if m.candidate_context is None or not isinstance(m.candidate_context_doc, Mapping):
        return None
    return {"sha256": m.candidate_context.sha256, "context": dict(m.candidate_context_doc)}


def _measured_artifacts(side: Any, artifacts: Mapping[str, Any]) -> dict[str, Any]:
    """身分列的 artifacts：daemon implementation 換成 live 量測的分類（分不出來為 ``None``），其他欄位照抄（ID-3）。"""
    live = under_test_rows(_nested(artifacts, "deployed_content", "daemon_live"))
    daemon = artifacts.get("daemon")
    return {**artifacts, "daemon": {**(daemon if isinstance(daemon, Mapping) else {}),
                                    "implementation": measured_implementation(side, live)}}


def _identity_from_reports(
    m: Any,
    side: Any,
    report_dir: Path,
    case_ids: Sequence[str],
    notes: list[str],
) -> dict[str, Any]:
    report_dir = Path(report_dir).resolve()
    expected_context = _expected_context(m)
    run_rows: list[dict[str, Any]] = []
    signatures: list[tuple[str, str]] = []
    for case_id in case_ids:
        case_report = _json_object(report_dir / case_id / _REPORT_NAME)
        if case_report is None or expected_context is None:
            _note_case(notes, case_id, "run context missing")
        elif case_report.get("stage3_context") is None:
            _note_case(notes, case_id, "run context missing")
        elif case_report.get("stage3_context") != expected_context:
            _note_case(notes, case_id, "run context mismatch")

        try:
            reboot_count = _case_reboot_count(m.repo_root, case_id, _load_rows(m))
        except Exception as exc:
            reboot_count = 0
            _note_case(notes, case_id, f"cannot establish DUT reboot allowance: {exception_label(exc)}")

        for run_dir in _run_directories(report_dir, case_id, notes):
            bridge = _json_object(run_dir / "bridge-manifest.json")
            if bridge is None:
                _note_case(notes, case_id, "bridge-manifest.json missing or invalid")
            elif bridge.get("closed_cleanly") is not True or bridge.get("failure") is not None:
                _note_case(notes, case_id, "bridge did not close cleanly")
            _verify_generation(run_dir, case_id, reboot_count, notes)

            manifest = _json_object(run_dir / "manifest.json")
            if manifest is None:
                _note_case(notes, case_id, "manifest.json missing or invalid")
                continue
            artifacts = manifest.get("artifacts")
            if not isinstance(artifacts, Mapping):
                _note_case(notes, case_id, "manifest artifacts missing or invalid")
                artifacts = {}
            context = manifest.get("stage3_context")
            if context is None:
                _note_case(notes, case_id, "run context missing")
            elif expected_context is None or context != expected_context:
                _note_case(notes, case_id, "run context mismatch")
            transport = manifest.get("transport")
            tool = manifest.get("tool")
            daemon = artifacts.get("daemon")
            cli = artifacts.get("cli")
            signature = {
                "cli_sha256": cli.get("sha256") if isinstance(cli, Mapping) else None,
                "daemon_implementation": daemon.get("implementation") if isinstance(daemon, Mapping) else None,
                "daemon_sha256": daemon.get("sha256") if isinstance(daemon, Mapping) else None,
                "daemon_package_tree_sha256": daemon.get("package_tree_sha256") if isinstance(daemon, Mapping) else None,
                "release_manifest_sha256": artifacts.get("release_manifest_sha256"),
                "transport_mode": transport.get("mode") if isinstance(transport, Mapping) else None,
                "tool_tree_sha256": tool.get("tree_sha256") if isinstance(tool, Mapping) else None,
            }
            signatures.append((case_id, json.dumps(signature, ensure_ascii=False, sort_keys=True)))
            run_rows.append({
                "case_id": case_id,
                "run_index": run_dir.name,
                "run_id": manifest.get("run_id"),
                "artifacts": _measured_artifacts(side, artifacts),
                "transport": dict(transport) if isinstance(transport, Mapping) else {},
                "tool": dict(tool) if isinstance(tool, Mapping) else {},
                "dut": dict(manifest.get("dut")) if isinstance(manifest.get("dut"), Mapping) else {},
                "stage3_context": context,
                "deployed_content": artifacts.get("deployed_content"),
                "source_files": _source_files(run_dir, case_id, notes),
            })

            cli_path = run_dir / "cli.ndjson"
            if not cli_path.is_file():
                _note_case(notes, case_id, "cli.ndjson missing")

    if signatures and any(value != signatures[0][1] for _, value in signatures[1:]):
        labels = _ids(tuple(dict.fromkeys(case_id for case_id, _ in signatures)))
        notes.append(f"artifact identity differs between L1.5 runs: {labels}")
    return {
        "runs": run_rows,
        "deployed_content": [row.get("deployed_content") for row in run_rows],
        "stage3_context": [row.get("stage3_context") for row in run_rows],
        "evidence_layer": "L1.5-docker" if m.dut.kind == "docker" else "L1.5",
    }


def _load_rows(m: Any) -> dict[str, Mapping[str, Any]]:
    from . import _read_case_rows

    return _read_case_rows(m)


def _docker_checks(
    m: Any,
    inst: Any,
    run: Callable[..., Any],
    rows: Sequence[Mapping[str, Any]],
    *,
    elapsed_s: float,
    budget_s: float,
    deadline: float,
    clock: Callable[[], float],
    notes: list[str],
) -> float:
    """在全部 func-test 結束後核對 image ID 與每案 DUT 容器殘留。"""
    run_ids: dict[str, str] = {}
    for row in rows:
        case_id = str(row.get("case_id", "suite"))
        run_id = row.get("run_id")
        dut = row.get("dut")
        if not isinstance(run_id, str) or _RUN_ID.fullmatch(run_id) is None:
            _note_case(notes, case_id, "docker run_id missing or invalid")
            continue
        if run_id in run_ids:
            _note_case(notes, case_id, f"docker run_id is duplicated: {run_id}")
            continue
        run_ids[run_id] = case_id
        image_id = dut.get("image_id") if isinstance(dut, Mapping) else None
        if image_id != m.dut.image_digest:
            _note_case(notes, case_id, f"docker image_id mismatch for run {run_id}")

    if not run_ids:
        for row in rows:
            _note_case(notes, str(row.get("case_id", "suite")), "docker run manifest unavailable")
        return elapsed_s

    for run_id, case_id in run_ids.items():
        remaining = _remaining_timeout(budget_s, elapsed_s, deadline, clock)
        if not math.isfinite(remaining) or remaining <= 0:
            detail = "suite timeout" if math.isfinite(remaining) else "suite timeout clock is invalid"
            _note_case(notes, case_id, f"{detail}; docker cleanup query skipped: {run_id}")
            break
        argv = ["docker", "ps", "-a", "--filter", f"name=sw-dut-{run_id}-g", "--format", "{{.Names}}"]
        try:
            result = run(argv, env=dict(inst.env), timeout=remaining)
        except Exception as exc:
            _note_case(notes, case_id, f"docker cleanup query failed for {run_id}: {exception_label(exc)}")
            continue
        elapsed = _elapsed_value(getattr(result, "elapsed_s", None))
        if elapsed is None:
            _note_case(notes, case_id, f"docker cleanup elapsed time invalid for {run_id}")
        else:
            elapsed_s += elapsed
            if elapsed_s > budget_s:
                _note_case(notes, case_id, "suite timeout")
        rc = getattr(result, "rc", None)
        if getattr(result, "timed_out", False) is True:
            _note_case(notes, case_id, f"docker cleanup query timed out for {run_id}")
            continue
        if isinstance(rc, bool) or not isinstance(rc, int) or rc != 0:
            _note_case(notes, case_id, f"docker cleanup query rc is not zero for {run_id}: {value_label(rc)}")
            continue
        output = getattr(result, "stdout", "")
        if isinstance(output, bytes):
            output = output.decode("utf-8", errors="replace")
        if not isinstance(output, str):
            _note_case(notes, case_id, f"docker cleanup output invalid for {run_id}")
            continue
        pattern = re.compile(rf"sw-dut-{re.escape(run_id)}-g[0-9]+")
        leftovers = [line for line in output.splitlines() if pattern.fullmatch(line)]
        if leftovers:
            _note_case(notes, case_id, f"leftover DUT container for {run_id}: {leftovers!r}")
    return elapsed_s


def _run_impl(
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
    _guard_state: dict[str, Any] | None = None,
) -> SuiteRun:
    """逐案執行 func-test，將每次 root 報告移入對應案例目錄。"""
    del spawn, now
    report_dir = Path(inst.report_dir).resolve()
    notes: list[str] = []
    audit_notes: list[str] = []
    product_fail = False
    elapsed_s = 0.0
    rc_values: list[int] = []
    identity: dict[str, Any] = {"runs": [], "deployed_content": [], "stage3_context": []}
    case_ids = tuple(case_ids)
    if _guard_state is not None:
        _guard_state.update(report_dir=report_dir, notes=notes, identity=identity,
                            product_fail=False, case_ids=case_ids, rc=None)

    if m.candidate_context is None or m.candidate_context_doc is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"run context unavailable (cases: {_ids(case_ids)})",))
    if m.platform != "linux":
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"unsupported L1.5 platform in 5B-1: {m.platform} ({_ids(case_ids)})",))
    if m.dut.kind not in {"local-process", "docker"}:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"unsupported L1.5 DUT kind in 5B-1: {m.dut.kind} ({_ids(case_ids)})",))
    selftest = m.suite.selftest_report
    if selftest is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"self-test report is not configured ({_ids(case_ids)})",))
    if m.dut.kind == "docker" and (not isinstance(m.dut.image_digest, str) or not m.dut.image_digest):
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"docker image ID is not configured ({_ids(case_ids)})",))
    budget = _suite_budget(m.suite.timeout_s)
    if budget is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout budget is invalid ({_ids(case_ids)})",))
    for token in m.suite.extra_args:
        if token not in {"--verbose", "-v"}:
            return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                            (f"unsupported func-test extra argument: {option_label(token)}",))
    # S-I：非預設執行地點的環境佐證；缺漏或與宣告不符時整側 INFRA，不啟動任何子行程。
    environment, environment_problem = execution_environment(m)
    if environment_problem is not None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, (f"{environment_problem} ({_ids(case_ids)})",))
    if environment is not None:
        identity["execution_environment"] = environment
    started_at = _clock_value(clock) if started_at is None else _finite_clock_value(started_at)
    if started_at is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout clock is invalid ({_ids(case_ids)})",))
    deadline = started_at + budget
    if not math.isfinite(deadline):
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout clock is invalid ({_ids(case_ids)})",))
    repo_root = Path(m.repo_root)
    selftest_path = Path(selftest.path)
    if not selftest_path.is_absolute():
        selftest_path = repo_root / selftest_path
    selftest_path = selftest_path.resolve()
    context_path = (repo_root / Path(m.candidate_context.path)).resolve()

    try:
        case_rows = _load_rows(m)
    except Exception as exc:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"cannot load frozen cases for {_ids(case_ids)}: {exception_label(exc)}",))

    # DP-10：處置在任何 func-test 子行程之前決定；不交給引擎的案只寫 NA 紀錄（EL-1）或什麼都不寫（其他地點）。
    plan = _side_plan(m, side)
    if isinstance(plan, str):
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, (f"{plan} ({_ids(case_ids)})",))
    all_case_ids = case_ids
    if plan is not None:
        known = {*plan.run_ids, *plan.na_rows, *plan.not_in_segment}
        # 列合法卻不在處置子集的案在任何子行程前整側 INFRA；列不合法者留給迴圈的 case 列檢查記 note。
        undisposed = [case_id for case_id in case_ids if case_id not in known
                      and isinstance(case_rows.get(case_id), Mapping)
                      and case_rows[case_id].get("suite") in _BRIDGE_SUITES]
        if undisposed:
            return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                            (f"case has no disposition row: {_ids(undisposed)}",))
        for case_id in case_ids:
            if case_id not in plan.na_rows:
                continue
            row = case_rows.get(case_id)
            if row is None or row.get("suite") not in _BRIDGE_SUITES:
                _note_case(notes, case_id, "case is not a supported bridge suite")
                continue
            _write_not_applicable(report_dir, case_id, plan.na_rows[case_id], plan.disposition_sha256, notes)
        case_ids = tuple(case_id for case_id in case_ids
                         if case_id not in plan.na_rows and case_id not in plan.not_in_segment)

    stopped_early = False
    for index, case_id in enumerate(case_ids):
        remaining = _remaining_timeout(budget, elapsed_s, deadline, clock)
        if not math.isfinite(remaining) or remaining <= 0:
            detail = "suite timeout" if math.isfinite(remaining) else "suite timeout clock is invalid"
            _note_case(notes, case_id, detail)
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run after suite timeout")
            stopped_early = True
            break
        row = case_rows.get(case_id)
        if row is None or row.get("suite") not in _BRIDGE_SUITES:
            _note_case(notes, case_id, "case is not a supported bridge suite")
            continue
        argv = [
            sys.executable,
            str(repo_root / "func-test" / "runner.py"),
            "--mode", "bridge",
            "--dut-mode", "docker" if m.dut.kind == "docker" else "local-process",
        ]
        if m.dut.kind == "docker":
            argv.extend(("--dut-image", m.dut.image_digest))
        argv.extend((
            "--report-dir", str(report_dir),
            "--selftest-report", str(selftest_path),
            "--case", case_id,
        ))
        if row.get("suite") == "l15-scenario":
            argv.append("--scenarios")
        argv.extend(str(value) for value in m.suite.extra_args)
        child_env = dict(inst.env)
        child_env["SW_STAGE3_RUN_CONTEXT"] = str(context_path)

        command_result = None
        launch_error: Exception | None = None
        try:
            command_result = run(argv, env=child_env, timeout=remaining)
        except (KeyboardInterrupt, SystemExit):
            try:
                _save_root_report(report_dir, case_id)
            except Exception as exc:
                _note_case(notes, case_id, f"cannot preserve interrupted report: {exception_label(exc)}")
            _write_release_copies(m, side, report_dir, case_id, notes)
            raise
        except Exception as exc:
            launch_error = exc
        try:
            saved_report = _save_root_report(report_dir, case_id)
        except Exception as exc:
            saved_report = None
            _note_case(notes, case_id, f"cannot preserve func-test report: {exception_label(exc)}")
        _write_release_copies(m, side, report_dir, case_id, notes)

        rc = getattr(command_result, "rc", None) if command_result is not None else None
        timed_out = getattr(command_result, "timed_out", None) if command_result is not None else None
        failed, infra = _case_verdict(
            saved_report, case_id=case_id, rc=rc, timed_out=timed_out, notes=notes,
        )
        product_fail = product_fail or failed
        if _guard_state is not None:
            _guard_state["product_fail"] = product_fail
        if launch_error is not None:
            _note_case(notes, case_id, f"func-test launch failed: {exception_label(launch_error)}")
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run after func-test launch failure")
            stopped_early = True
            break
        if command_result is None:
            _note_case(notes, case_id, "func-test returned no command result")
            continue

        elapsed = getattr(command_result, "elapsed_s", None)
        if isinstance(rc, int) and not isinstance(rc, bool):
            rc_values.append(rc)
        elapsed_value = _elapsed_value(elapsed)
        if elapsed_value is None:
            _note_case(notes, case_id, "func-test elapsed time is invalid")
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run because elapsed time is unknown")
            stopped_early = True
            break
        elapsed_s += elapsed_value
        if elapsed_s > budget:
            _note_case(notes, case_id, "suite timeout")

        if infra and timed_out is True:
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run after func-test timeout")
            stopped_early = True
            break

    try:
        identity = _identity_from_reports(m, side, report_dir, case_ids, notes)
        if environment is not None:
            identity["execution_environment"] = environment
    except Exception as exc:
        _note_case(notes, case_ids[0] if case_ids else "suite",
                   f"cannot inspect L1.5 evidence: {exception_label(exc)}")
    if _guard_state is not None:
        _guard_state["identity"] = identity
    if m.dut.kind == "docker":
        try:
            elapsed_s = _docker_checks(
                m, inst, run, identity.get("runs", ()), elapsed_s=elapsed_s, budget_s=budget,
                deadline=deadline, clock=clock, notes=notes,
            )
        except Exception as exc:
            _note_case(notes, case_ids[0] if case_ids else "suite",
                       f"docker cleanup inspection failed: {exception_label(exc)}")

    match_paths = release_match_paths(m, side)
    # 2026-12-23 編排者裁決：映像檢查結果交給掃描；沒有確認時 setuid 執行中的程序不得排除。
    scan = release_check.settled_exe_scan(
        probe, match_paths, not_before=not_before,
        image_checked=release_check.launch_images_verified(match_paths),
    )
    if scan is None:
        notes.append(f"leaked daemon unknown (cases: {_ids(all_case_ids)})")
    else:
        leaked = tuple(pid for pid in scan.pids if pid != os.getpid())
        if leaked:
            notes.append(f"leaked daemon: {leaked!r} (cases: {_ids(all_case_ids)})")
        audit_notes.extend(
            f"leaked daemon scan excluded: pid={item.pid} comm={name_label(item.comm)} starttime={item.starttime}"
            f"{release_check.excluded_audit_suffix(item)}"
            for item in scan.excluded
        )

    try:
        finished_at = _clock_value(clock)
        if finished_at is None:
            _note_case(notes, case_ids[-1] if case_ids else "suite", "suite timeout clock is invalid")
        elif finished_at > deadline:
            _note_case(notes, case_ids[-1] if case_ids else "suite", "suite timeout")
    except Exception as exc:
        _note_case(notes, case_ids[-1] if case_ids else "suite",
                   f"suite timeout clock check failed: {exception_label(exc)}")

    if stopped_early and not notes:
        notes.append(f"suite stopped early (cases: {_ids(all_case_ids)})")
    rc_result: int | None
    if not rc_values:
        rc_result = None
    elif any(value not in {0, 1} for value in rc_values):
        rc_result = next(value for value in rc_values if value not in {0, 1})
    elif any(value == 1 for value in rc_values):
        rc_result = 1
    else:
        rc_result = 0
    if _guard_state is not None:
        _guard_state["rc"] = rc_result
    if product_fail:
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
    """執行 L1.5，任何後續例外都保留已核對的產品 FAIL。"""
    guard_state: dict[str, Any] = {}
    try:
        return _run_impl(
            m, side, inst, run=run, spawn=spawn, now=now, probe=probe, case_ids=case_ids,
            not_before=not_before, clock=clock, started_at=started_at, _guard_state=guard_state,
        )
    except (KeyboardInterrupt, SystemExit):
        raise
    except Exception as exc:
        try:
            report_dir = guard_state.get("report_dir", Path(inst.report_dir).resolve())
        except Exception:
            report_dir = Path.cwd()
        notes = guard_state.get("notes")
        if not isinstance(notes, list):
            notes = []
        case_ids_value = guard_state.get("case_ids", tuple(case_ids))
        case_id = case_ids_value[-1] if case_ids_value else "suite"
        _note_case(notes, str(case_id), f"l15 run: {exception_label(exc)}")
        identity = guard_state.get("identity")
        if not isinstance(identity, Mapping):
            identity = {"runs": [], "deployed_content": [], "stage3_context": []}
        status = "FAIL" if guard_state.get("product_fail") is True else "INFRA_ERROR"
        return SuiteRun(status, guard_state.get("rc"), report_dir, identity,
                        tuple(dict.fromkeys(notes)))


__all__ = ["run"]
