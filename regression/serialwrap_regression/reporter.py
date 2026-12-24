"""md/json 報表——重用 realhw write_reports＋run meta 烙 family/issues 追溯。

run_loop reporter 契約＝物件有 ``build_reports(run_result) -> dict``；
duck-typing 消費 RunResult 屬性，不 import testpilot（CI 可測）。
"""
from __future__ import annotations

import shutil
from pathlib import Path
from typing import Any

from serialwrap_regression import core


class RegressionReporter:
    """寫出 realhw 慣有報告並回傳 run_loop 摘要 payload。"""

    def __init__(self, plugin: Any) -> None:
        self._plugin = plugin

    def _side_cli(self, cfg: dict[str, Any], exe: str) -> Any:
        """終點 ``daemon status`` 用的本側 CLI：優先沿用 ``ctx.sw``，沒有 ctx 時以同一 exe／endpoint 建立。"""
        ctx = getattr(self._plugin, "ctx", None)
        if ctx is not None and getattr(ctx, "sw", None) is not None:
            return ctx.sw
        from realhw import drivers
        from serialwrap_regression.preflight import side_endpoint

        endpoint = side_endpoint(cfg)
        return drivers.SwCli(exe=exe, endpoint=endpoint) if endpoint else drivers.SwCli(exe=exe)

    def build_reports(self, run_result: Any) -> dict[str, Any]:
        core.ensure_realhw_importable()
        from realhw import harness as rh

        registry = {case.id: case for case in core.load_registry()}
        results = rh.reconcile_results_with_run(list(self._plugin.run_results), run_result)
        hints = {
            case_id: (registry[case_id].hints if case_id in registry else ())
            for case_id, _ in results
        }

        artifacts = dict(getattr(run_result, "artifacts", {}) or {})
        meta = dict(artifacts.get("regression_meta") or self._plugin.run_meta or {})
        meta.pop("fw_ver", None)
        from realhw import deployed_content

        cfg = self._plugin._load_cfg()
        exe = str(cfg.get("serialwrap_exe") or "serialwrap")
        # P-4：終點量測與起點用同一個解析後的 CLI（prepare_run 記在 plugin.resolved_exe）。
        resolved = getattr(self._plugin, "resolved_exe", None)
        if isinstance(resolved, str) and resolved:
            exe = resolved
        install_value = meta.pop("deployed_content_install", None)
        start = meta.pop("deployed_content_start", None)
        if not isinstance(start, dict):
            start = {
                "schema_version": deployed_content.SCHEMA,
                "measured_at": None,
                "cli_configured": exe,
                "cli_resolved": None,
                "cli_sha256": None,
                "install_dir": None,
                "release_manifest_sha256": None,
                "bundle_tree_sha256": None,
                "runtime_tree_sha256": None,
                "entry_dir_sha256": None,
                "daemon_configured": None,
                "daemon_resolved": None,
                "daemon_sha256": None,
                "error": "not_measured",
            }
        end = rh.measure_deployed(exe)
        live = list(meta.pop("deployed_content_live", []) or [])
        if live:
            # P-4：終點 live 量測，pid 取當下 daemon status（經本側 ctx.sw，有 endpoint 時帶 --endpoint）。
            install = Path(install_value) if isinstance(install_value, str) and install_value else None
            live.append(rh.end_live_daemon(self._side_cli(cfg, exe), install))
        meta["deployed_content"] = deployed_content.bracket(start, end, live=live)
        meta["run_id"] = str(getattr(run_result, "run_id", "") or "")
        meta["issues_map"] = {
            case_id: list(registry[case_id].issues) for case_id, _ in results if case_id in registry
        }
        # 待補 issue 的 case（Stage 0 pending_issue）：報表需可辨識，避免與「已掛 issue」混淆。
        meta["pending_issue_cases"] = sorted(
            case_id for case_id, _ in results if case_id in registry and registry[case_id].pending_issue
        )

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
        summary = rh.build_run_summary(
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
        rh.write_reports(report_dir, meta, results, hints)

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
            "plugin": "serialwrap_regression",
            "run_id": meta.get("run_id", ""),
            "deployed_version": meta.get("version", ""),
            "report_dir": str(report_dir),
            "reports": reports,
            "diagnostic_counts": diagnostic_counts,
            "cases": len(results),
        }
