"""L1.5 func-test adapter，逐案保存原始報告並核對收尾證據。"""

from __future__ import annotations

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

from tools.stage3 import release_check
from . import SuiteRun, release_match_paths


_BRIDGE_SUITES = frozenset({"func-test", "l15-scenario"})
_RUN_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")


def _note_case(notes: list[str], case_id: str, detail: str) -> None:
    notes.append(f"{case_id}: {detail}")


def _clock_value(clock: Callable[[], float]) -> float | None:
    try:
        value = clock()
    except Exception:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    try:
        converted = float(value)
    except (OverflowError, ValueError):
        return None
    return converted if math.isfinite(converted) else None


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


def _json_object(path: Path) -> dict[str, Any] | None:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def _save_root_report(report_dir: Path, case_id: str) -> Path | None:
    source = report_dir / "func-test-report.json"
    if not source.is_file():
        return None
    destination = report_dir / case_id / "func-test-report.json"
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise FileExistsError(f"per-case func-test report already exists: {case_id}")
    source.replace(destination)
    return destination


def _case_verdict(
    report_path: Path | None,
    *,
    case_id: str,
    rc: Any,
    timed_out: Any,
    notes: list[str],
) -> tuple[bool, bool]:
    """回傳 (可核對的產品 FAIL, 有 INFRA)，統一處理報告、runner 與逾時狀態。"""
    report = _json_object(report_path) if report_path is not None else None
    if report is None:
        _note_case(notes, case_id, "func-test report missing or invalid")
        return False, True
    results = report.get("results")
    if (not isinstance(results, list) or not results
            or not all(isinstance(item, Mapping) for item in results)):
        _note_case(notes, case_id, "func-test report incomplete or contains a different case set")
        return False, True
    if not all(item.get("case_id") == case_id for item in results):
        _note_case(notes, case_id, "func-test report incomplete or contains a different case set")
        return False, True

    verdicts = [item.get("verdict") for item in results]
    infra = False
    if report.get("complete") is not True:
        _note_case(notes, case_id, "func-test report incomplete")
        infra = True

    product_fail = False
    if "FAIL" in verdicts:
        assert report_path is not None
        expected_bridge_dir = (report_path.parent.parent / case_id / "bridge").resolve()
        for item in results:
            if item.get("verdict") != "FAIL":
                continue
            evidence_dir = item.get("evidence_dir")
            evidence_path: Path | None = None
            if isinstance(evidence_dir, str) and evidence_dir:
                try:
                    evidence_path = Path(evidence_dir).resolve()
                except (OSError, RuntimeError, ValueError):
                    evidence_path = None
            valid_run_name = (
                evidence_path is not None
                and re.fullmatch(r"(?:0|[1-9][0-9]*)", evidence_path.name) is not None
            )
            if (not valid_run_name or evidence_path.parent != expected_bridge_dir
                    or not evidence_path.is_dir() or not (evidence_path / "manifest.json").is_file()):
                _note_case(notes, case_id, "func-test FAIL evidence is not verifiable")
                infra = True
                continue
            product_fail = True

    if "SKIP" in verdicts:
        _note_case(notes, case_id, f"required case skipped: {case_id}")
        infra = True
    if "INSUFFICIENT_EVIDENCE" in verdicts:
        _note_case(notes, case_id, "func-test reported INSUFFICIENT_EVIDENCE")
        infra = True
    known_verdicts = {"PASS", "FAIL", "SKIP", "INSUFFICIENT_EVIDENCE"}
    unknown = [value for value in verdicts if not isinstance(value, str) or value not in known_verdicts]
    if unknown:
        _note_case(notes, case_id, f"func-test reported invalid verdict: {unknown!r}")
        infra = True

    if isinstance(rc, bool) or not isinstance(rc, int) or rc not in {0, 1}:
        _note_case(notes, case_id, f"func-test rc is outside {{0, 1}}: {rc!r}")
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
        _note_case(notes, case_id, f"func-test timeout state is invalid: {timed_out!r}")
        infra = True
    if not product_fail and not all(value == "PASS" for value in verdicts):
        infra = True
    return product_fail, infra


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
    bridge_root = report_dir / case_id / "bridge"
    try:
        directories = sorted((path for path in bridge_root.iterdir() if path.is_dir()), key=lambda path: path.name)
    except FileNotFoundError:
        directories = []
    except OSError as exc:
        _note_case(notes, case_id, f"cannot enumerate bridge runs: {type(exc).__name__}: {exc}")
        return []
    if not directories:
        _note_case(notes, case_id, "missing bridge run evidence")
    return directories


def _verify_generation(run_dir: Path, case_id: str, reboot_count: int, notes: list[str]) -> None:
    wire_path = run_dir / "wire.ndjson"
    try:
        lines = wire_path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError) as exc:
        _note_case(notes, case_id, f"wire evidence unavailable: {type(exc).__name__}")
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


def _identity_from_reports(
    m: Any,
    report_dir: Path,
    case_ids: Sequence[str],
    notes: list[str],
) -> dict[str, Any]:
    expected_context = _expected_context(m)
    run_rows: list[dict[str, Any]] = []
    signatures: list[tuple[str, str]] = []
    for case_id in case_ids:
        case_report = _json_object(report_dir / case_id / "func-test-report.json")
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
            _note_case(notes, case_id, f"cannot establish DUT reboot allowance: {type(exc).__name__}: {exc}")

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
                "artifacts": dict(artifacts),
                "transport": dict(transport) if isinstance(transport, Mapping) else {},
                "tool": dict(tool) if isinstance(tool, Mapping) else {},
                "dut": dict(manifest.get("dut")) if isinstance(manifest.get("dut"), Mapping) else {},
                "stage3_context": context,
                "deployed_content": artifacts.get("deployed_content"),
            })

            cli_path = run_dir / "cli.ndjson"
            if not cli_path.is_file():
                _note_case(notes, case_id, "cli.ndjson missing")

    if signatures and any(value != signatures[0][1] for _, value in signatures[1:]):
        labels = ", ".join(dict.fromkeys(case_id for case_id, _ in signatures))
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
            _note_case(notes, case_id, f"docker cleanup query failed for {run_id}: {type(exc).__name__}: {exc}")
            continue
        elapsed = getattr(result, "elapsed_s", None)
        if (isinstance(elapsed, bool) or not isinstance(elapsed, (int, float))
                or not math.isfinite(float(elapsed)) or elapsed < 0):
            _note_case(notes, case_id, f"docker cleanup elapsed time invalid for {run_id}")
        else:
            elapsed_s += float(elapsed)
            if elapsed_s > budget_s:
                _note_case(notes, case_id, "suite timeout")
        rc = getattr(result, "rc", None)
        if getattr(result, "timed_out", False) is True:
            _note_case(notes, case_id, f"docker cleanup query timed out for {run_id}")
            continue
        if isinstance(rc, bool) or not isinstance(rc, int) or rc != 0:
            _note_case(notes, case_id, f"docker cleanup query rc is not zero for {run_id}: {rc!r}")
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
) -> SuiteRun:
    """逐案執行 func-test，將每次 root 報告移入對應案例目錄。"""
    del spawn, now
    report_dir = Path(inst.report_dir)
    notes: list[str] = []
    audit_notes: list[str] = []
    product_fail = False
    elapsed_s = 0.0
    rc_values: list[int] = []
    identity: dict[str, Any] = {"runs": [], "deployed_content": [], "stage3_context": []}
    case_ids = tuple(case_ids)

    if m.candidate_context is None or m.candidate_context_doc is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"run context unavailable (cases: {', '.join(case_ids)})",))
    if m.platform != "linux":
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"unsupported L1.5 platform in 5B-1: {m.platform} ({', '.join(case_ids)})",))
    if m.dut.kind not in {"local-process", "docker"}:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"unsupported L1.5 DUT kind in 5B-1: {m.dut.kind} ({', '.join(case_ids)})",))
    selftest = m.suite.selftest_report
    if selftest is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"self-test report is not configured ({', '.join(case_ids)})",))
    if m.dut.kind == "docker" and (not isinstance(m.dut.image_digest, str) or not m.dut.image_digest):
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"docker image ID is not configured ({', '.join(case_ids)})",))
    budget = m.suite.timeout_s
    if isinstance(budget, bool) or not isinstance(budget, (int, float)) or not math.isfinite(float(budget)) or budget <= 0:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout budget is invalid ({', '.join(case_ids)})",))
    budget = float(budget)
    for token in m.suite.extra_args:
        if token not in {"--verbose", "-v"}:
            return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                            (f"unsupported func-test extra argument: {token}",))
    started_at = _clock_value(clock)
    if started_at is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout clock is invalid ({', '.join(case_ids)})",))
    deadline = started_at + budget
    if not math.isfinite(deadline):
        return SuiteRun("INFRA_ERROR", None, report_dir, identity,
                        (f"suite timeout clock is invalid ({', '.join(case_ids)})",))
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
                        (f"cannot load frozen cases for {', '.join(case_ids)}: {type(exc).__name__}: {exc}",))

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
                _note_case(notes, case_id, f"cannot preserve interrupted report: {type(exc).__name__}: {exc}")
            raise
        except Exception as exc:
            launch_error = exc
        try:
            saved_report = _save_root_report(report_dir, case_id)
        except Exception as exc:
            saved_report = None
            _note_case(notes, case_id, f"cannot preserve func-test report: {type(exc).__name__}: {exc}")

        rc = getattr(command_result, "rc", None) if command_result is not None else None
        timed_out = getattr(command_result, "timed_out", None) if command_result is not None else None
        failed, infra = _case_verdict(
            saved_report, case_id=case_id, rc=rc, timed_out=timed_out, notes=notes,
        )
        product_fail = product_fail or failed
        if launch_error is not None:
            _note_case(notes, case_id, f"func-test launch failed: {type(launch_error).__name__}: {launch_error}")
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
        if (isinstance(elapsed, bool) or not isinstance(elapsed, (int, float))
                or not math.isfinite(float(elapsed)) or elapsed < 0):
            _note_case(notes, case_id, "func-test elapsed time is invalid")
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run because elapsed time is unknown")
            stopped_early = True
            break
        elapsed_s += float(elapsed)
        if elapsed_s > budget:
            _note_case(notes, case_id, "suite timeout")

        if infra and timed_out is True:
            for skipped in case_ids[index + 1:]:
                _note_case(notes, skipped, "case not run after func-test timeout")
            stopped_early = True
            break

    try:
        identity = _identity_from_reports(m, report_dir, case_ids, notes)
    except Exception as exc:
        _note_case(notes, case_ids[0] if case_ids else "suite",
                   f"cannot inspect L1.5 evidence: {type(exc).__name__}: {exc}")
    if m.dut.kind == "docker":
        try:
            elapsed_s = _docker_checks(
                m, inst, run, identity.get("runs", ()), elapsed_s=elapsed_s, budget_s=budget,
                deadline=deadline, clock=clock, notes=notes,
            )
        except Exception as exc:
            _note_case(notes, case_ids[0] if case_ids else "suite",
                       f"docker cleanup inspection failed: {type(exc).__name__}: {exc}")

    try:
        match_paths = release_match_paths(m, side)
        raw_scan = release_check._safe_probe(
            probe, "scan_by_exe", match_paths, not_before=not_before,
        )
    except Exception:
        raw_scan = None
    scan = release_check.validate_exe_scan(raw_scan, not_before=not_before)
    if scan is None:
        notes.append(f"leaked daemon unknown (cases: {', '.join(case_ids)})")
    else:
        leaked = tuple(pid for pid in scan.pids if pid != os.getpid())
        if leaked:
            notes.append(f"leaked daemon: {leaked!r} (cases: {', '.join(case_ids)})")
        audit_notes.extend(
            f"leaked daemon scan excluded: pid={item.pid} comm={item.comm} starttime={item.starttime}"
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
                   f"suite timeout clock check failed: {type(exc).__name__}: {exc}")

    if stopped_early and not notes:
        notes.append(f"suite stopped early (cases: {', '.join(case_ids)})")
    rc_result: int | None
    if not rc_values:
        rc_result = None
    elif any(value not in {0, 1} for value in rc_values):
        rc_result = next(value for value in rc_values if value not in {0, 1})
    elif any(value == 1 for value in rc_values):
        rc_result = 1
    else:
        rc_result = 0
    if product_fail:
        status = "FAIL"
    elif notes:
        status = "INFRA_ERROR"
    else:
        status = "PASS"
    return SuiteRun(status, rc_result, report_dir, identity, tuple(dict.fromkeys((*notes, *audit_notes))))


__all__ = ["run"]
