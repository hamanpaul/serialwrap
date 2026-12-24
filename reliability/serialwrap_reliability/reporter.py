"""md/json 報表——重用 realhw write_reports 產物＋run meta 烙 deployed serialwrap 版本。

run_loop 的 reporter 契約（契約 C14）＝物件有 ``build_reports(run_result) -> dict``；
本檔以 duck-typing 消費 RunResult 屬性，不 import testpilot（CI 可測）。
"""
from __future__ import annotations

import shutil
from pathlib import Path
from typing import Any

from serialwrap_reliability import core


class ReliabilityReporter:
    """寫出 realhw 慣有報告並回傳 run_loop 摘要 payload。"""

    def __init__(self, plugin: Any) -> None:
        self._plugin = plugin

    def build_reports(self, run_result: Any) -> dict[str, Any]:
        core.ensure_realhw_importable()
        from realhw import harness

        registry = {case.id: case for case in core.load_registry()}
        results = harness.reconcile_results_with_run(list(self._plugin.run_results), run_result)
        hints = {
            case_id: (registry[case_id].hints if case_id in registry else ())
            for case_id, _ in results
        }

        artifacts = dict(getattr(run_result, "artifacts", {}) or {})
        meta = dict(artifacts.get("realhw_meta") or self._plugin.run_meta or {})
        meta.pop("fw_ver", None)
        meta["run_id"] = str(getattr(run_result, "run_id", "") or "")

        excluded = list(
            artifacts.get("excluded")
            if "excluded" in artifacts
            else (getattr(self._plugin, "excluded_cases", None) or [])
        )
        raw_total = artifacts.get("expected_total")
        if raw_total is None:
            raw_total = getattr(self._plugin, "expected_total", None)
        expected_total = int(raw_total) if isinstance(raw_total, int) and raw_total > 0 else (len(results) + len(excluded))

        run_status = str(getattr(run_result, "status", "ok") or "ok")
        run_abort = artifacts.get("run_abort")
        aborted = run_status == "aborted" or bool(run_abort)
        summary = harness.build_run_summary(
            results,
            excluded,
            total_cases=expected_total,
            aborted=aborted,
        )
        executed = summary["passed"] + summary["failed"] + summary["runtime_skipped"]
        overall = (
            "PASS"
            if (not aborted and run_status == "ok" and executed > 0 and summary["failed"] == 0 and summary["runtime_skipped"] == 0)
            else "FAIL"
        )
        meta["run_status"] = run_status
        meta["overall"] = overall
        meta["summary"] = summary
        meta["excluded"] = excluded
        if run_abort:
            meta["run_abort"] = run_abort

        ctx = getattr(self._plugin, "ctx", None)
        report_dir = (
            Path(ctx.report_dir)
            if ctx is not None
            else Path(getattr(run_result, "artifact_dir"))
        )
        harness.write_reports(report_dir, meta, results, hints)

        artifact_dir = Path(getattr(run_result, "artifact_dir"))
        artifact_dir.mkdir(parents=True, exist_ok=True)
        reports: dict[str, str] = {}
        for name in ("report.md", "report.json"):
            src = report_dir / name
            dst = artifact_dir / name
            if src.is_file() and src.resolve() != dst.resolve():
                shutil.copy2(src, dst)
            reports[name] = str(dst)

        diagnostic_counts: dict[str, int] = {}
        for record in getattr(run_result, "cases", []) or []:
            retry = getattr(record, "retry", None)
            status = str(getattr(retry, "diagnostic_status", "") or "?")
            diagnostic_counts[status] = diagnostic_counts.get(status, 0) + 1

        return {
            "plugin": "serialwrap_reliability",
            "run_id": meta.get("run_id", ""),
            "deployed_version": meta.get("version", ""),
            "report_dir": str(report_dir),
            "reports": reports,
            "diagnostic_counts": diagnostic_counts,
            "cases": len(results),
        }
