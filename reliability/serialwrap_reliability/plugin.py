"""testpilot PluginBase glue——薄殼；邏輯集中在 core.py 與 testbed_loader.py。"""
from __future__ import annotations

import datetime as dt
import os
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any, Sequence

import yaml
from testpilot.api import PluginBase, PreparedRun, fail

from serialwrap_reliability import core
from serialwrap_reliability.testbed_loader import testbed_to_cfg


class PreflightRefused(RuntimeError):
    """suite-refuse：preflight 缺項時整場拒跑。"""


# 優先讀取 reliability 專屬變數，其次相容 SW_STAGE3_TESTBED（5b177e9-2：缺 serialwrap_reliability 區段時拒跑）。
RELIABILITY_TESTBED_ENV = "SW_RELIABILITY_TESTBED"
TESTBED_ENV = "SW_STAGE3_TESTBED"


class _ReliabilityRunner:
    """薄 runner：照常逐案執行，並於收尾核對 N3 五類加總與 N5 全排除報告。"""

    def __init__(self, plugin: "Plugin") -> None:
        self._plugin = plugin

    def run(self, context: Any) -> None:
        for case in context.cases:
            context.run_case(case)
        if not context.cases:
            self._plugin._write_all_excluded_report(context)
        if getattr(context, "abort", None) is None:
            mismatch = self._plugin._check_summary_counts()
            if mismatch is not None:
                context.stop("summary_count_mismatch")


class Plugin(PluginBase):
    """serialwrap-reliability：realhw 引擎的 testpilot 前端。"""

    api_version = "2.0"

    def __init__(self) -> None:
        self.run_results: list[tuple[str, Any]] = []
        self.excluded_cases: list[dict[str, Any]] = []
        self.expected_total: int = 0
        self.run_meta: dict[str, Any] = {}
        self.ctx: Any = None
        self._cfg: dict[str, Any] | None = None
        self._missing_caps: dict[str, str] = {}
        self._benchlock_fd: int | None = None
        self._broken_by: str | None = None
        self._longruns: dict[str, core.LongrunRunner] = {}

    @property
    def name(self) -> str:
        return "serialwrap_reliability"

    @property
    def version(self) -> str:
        return "0.1.0"

    def execution_policy(self, case: dict[str, Any]) -> dict[str, Any]:
        return {"mode": "sequential", "max_concurrency": 1}

    def _plugin_root(self) -> Path:
        return Path(getattr(self, "plugin_root", Path(__file__).resolve().parent))

    def _load_cfg(self) -> dict[str, Any]:
        if self._cfg is None:
            raw = yaml.safe_load(self._testbed_path().read_text(encoding="utf-8")) or {}
            self._cfg = testbed_to_cfg(raw)
        return self._cfg

    def _default_testbed_path(self) -> Path:
        local = self._plugin_root() / "testbed.yaml"
        return local if local.is_file() else self._plugin_root() / "testbed.yaml.example"

    def _testbed_path(self) -> Path:
        """``SW_RELIABILITY_TESTBED`` → ``SW_STAGE3_TESTBED`` → plugin 目錄的 ``testbed.yaml`` → ``testbed.yaml.example``。"""
        for env_name in (RELIABILITY_TESTBED_ENV, TESTBED_ENV):
            named = os.environ.get(env_name)
            if named:
                return Path(named)
        return self._default_testbed_path()

    def _load_cfg_for_discover(self) -> dict[str, Any]:
        """V053-e6a6562-4：``list-cases`` 只設共用 ``SW_STAGE3_TESTBED`` 且為 regression 格式時改退回預設範本，
        不快取進 ``self._cfg``，保留 ``prepare_run()`` 對錯誤格式 testbed 的拒跑防線。
        """
        if self._cfg is not None:
            return self._cfg
        try:
            return self._load_cfg()
        except ValueError:
            if not os.environ.get(RELIABILITY_TESTBED_ENV) and os.environ.get(TESTBED_ENV):
                raw = yaml.safe_load(self._default_testbed_path().read_text(encoding="utf-8")) or {}
                return testbed_to_cfg(raw)
            raise

    def discover_cases(self) -> list[dict[str, Any]]:
        return core.build_case_dicts(core.load_registry(), self._load_cfg_for_discover())

    def prepare_run(self, case_ids: Sequence[str] | None) -> PreparedRun:
        self.run_results = []
        self.excluded_cases = []
        self.expected_total = 0
        self._broken_by = None
        self._longruns = {}
        self.ctx = None
        try:
            cfg = self._load_cfg()
        except (OSError, ValueError, yaml.YAMLError) as exc:
            raise PreflightRefused(f"preflight 拒跑：testbed 無效（{exc}）") from None
        preflight = core.run_preflight(cfg)
        self._benchlock_fd = preflight["benchlock_fd"]
        if not preflight["ok"]:
            self._release_benchlock()
            raise PreflightRefused("preflight 拒跑：" + "；".join(preflight["problems"]))

        self._missing_caps = dict(preflight["missing_caps"])
        requested = {str(case_id).strip() for case_id in (case_ids or []) if str(case_id).strip()}
        discovered = self.discover_cases()
        known = {str(case["id"]) for case in discovered}
        missing = sorted(requested - known)
        if missing:
            self._release_benchlock()
            raise ValueError(f"未知 case id：{','.join(missing)}")

        # C8：受測 daemon 的身分；設了 candidate_bundle 而與它不同時整場拒跑。
        daemon_subject, refusals = core.inspect_subject(cfg, preflight.get("daemon_status"))
        if refusals:
            self._release_benchlock()
            raise PreflightRefused("preflight 拒跑：" + "；".join(refusals))

        head = subprocess.run(
            ["git", "-C", str(core.REPO_ROOT), "rev-parse", "--short", "HEAD"],
            check=False,
            capture_output=True,
            text=True,
        ).stdout.strip()
        self.run_meta = {
            "version": str(preflight["deployed_version"]).strip(),
            "git": head,
            "subject": daemon_subject,
            "tiers": "plugin",
            "started_at": dt.datetime.now().strftime("%y%m%d-%H%M%S"),
            "preflight_notes": list(preflight["problems"]) + list(preflight.get("notes", [])),
            "cross_os_guard": preflight.get("cross_os_guard", "unconfigured"),
            "cross_os_detail": preflight.get("cross_os_detail"),
            "boards": [
                {
                    "com": str(board.get("com", "")),
                    "alias": str(board.get("alias", "")),
                    "serial": str(board.get("serial", "")),
                    "platform": str(board.get("platform", "")),
                }
                for board in cfg.get("boards", [])
            ],
        }
        cases, excluded = core.partition_for_run(discovered, requested, missing_caps=self._missing_caps)
        self.excluded_cases = list(excluded)
        self.expected_total = len(cases) + len(excluded)
        return PreparedRun(
            cases=cases,
            artifacts={
                "realhw_meta": dict(self.run_meta),
                "missing_caps": dict(self._missing_caps),
                "excluded": list(excluded),
                "expected_total": self.expected_total,
            },
        )

    def _release_benchlock(self) -> None:
        """拒跑時放掉 bench 鎖；之後 TestPilot 不會再呼叫任何收尾。"""
        if self._benchlock_fd is not None:
            os.close(self._benchlock_fd)
            self._benchlock_fd = None

    def setup_env(self, case: dict[str, Any], topology: Any) -> bool:
        if self.ctx is None:
            ts = self.run_meta.get("started_at") or dt.datetime.now().strftime("%y%m%d-%H%M%S")
            report_dir = Path.home() / "b-log" / "realhw-reports" / f"tp-{ts}"
            self.ctx = core.build_ctx(self._load_cfg(), report_dir)
        return True

    def execute_step(self, case: dict[str, Any], step: dict[str, Any], topology: Any) -> dict[str, Any]:
        case_id = str(case.get("id", "?"))
        meta = dict(case.get("metadata") or {})
        started = time.monotonic()
        if str(step.get("action") or "run_case") == "longrun_checkpoint":
            return self._execute_checkpoint(case, step, case_id, meta, started)

        skip = core.runtime_skip(meta, self._missing_caps, self._broken_by)
        if skip is not None:
            reason_code, comment = skip
            result = core.make_skip_result(reason_code, comment)
        else:
            result = core.run_case_blackbox(case_id, self.ctx)
        self.run_results.append((case_id, result))
        return {
            "success": True,
            "outcome": "completed",
            "output": str(getattr(result, "reason", "") or getattr(result, "verdict", "")),
            "captured": {"realhw": core.result_to_dict(result)},
            "timing": time.monotonic() - started,
        }

    def _execute_checkpoint(
        self,
        case: dict[str, Any],
        step: dict[str, Any],
        case_id: str,
        meta: dict[str, Any],
        started: float,
    ) -> dict[str, Any]:
        runner = self._longruns.get(case_id)
        if runner is None:
            skip = core.runtime_skip(meta, self._missing_caps, self._broken_by)
            if skip is not None:
                reason_code, comment = skip
                runner = core.LongrunRunner.skipped(core.make_skip_result(reason_code, comment))
            else:
                runner = core.LongrunRunner(
                    run_fn=lambda: core.run_case_blackbox(case_id, self.ctx),
                    snapshots_path=self.ctx.report_dir / case_id / "snapshots.ndjson",
                    duration_s=int(self.ctx.cfg.get("duration_s") or 0),
                )
                runner.start()
            self._longruns[case_id] = runner

        total = len(case.get("steps") or []) or 1
        index = core.checkpoint_index(str(step.get("id", "")), fallback=total)
        progress = runner.wait_checkpoint(index, total)
        return {
            "success": True,
            "outcome": "completed",
            "output": (
                f"checkpoint {index}/{total}"
                f"（snapshots={progress['snapshots_seen']}，finished={progress['finished']}）"
            ),
            "captured": {"progress": progress},
            "timing": time.monotonic() - started,
        }

    def evaluate(self, case: dict[str, Any], results: dict[str, Any]) -> bool:
        case_id = str(case.get("id", "?"))
        runner = self._longruns.pop(case_id, None)
        if runner is not None:
            result = runner.result()
            self.run_results.append((case_id, result))
            result_dict = core.result_to_dict(result)
        else:
            result_dict = None
            for step_result in (results.get("steps") or {}).values():
                captured = (step_result or {}).get("captured") or {}
                if "realhw" in captured:
                    result_dict = captured["realhw"]
            if result_dict is None:
                return fail(
                    case,
                    "Inconclusive",
                    "execute_step 未產出 realhw 結果",
                    reason_code="adapter_no_result",
                )

        spec = core.failure_spec(result_dict)
        if spec is None:
            return True
        result_type, comment, reason_code = spec
        return fail(case, result_type, comment, reason_code=reason_code)

    def teardown(self, case: dict[str, Any], topology: Any) -> None:
        case_id = str(case.get("id", "?"))
        runner = self._longruns.pop(case_id, None)
        if runner is not None:
            self.run_results.append((case_id, runner.result()))
        if self.ctx is None:
            return
        boards = [str(board["com"]) for board in self.ctx.cfg.get("boards", [])]
        try:
            not_ready = core.recover_boards(self.ctx, boards)
        except Exception:
            if self._broken_by is None:
                self._broken_by = case_id
        else:
            if not_ready and self._broken_by is None:
                self._broken_by = case_id
        if shutil.which("tmux") is not None:
            try:
                core.sweep_tmux(str(self.ctx.cfg.get("tmux_prefix") or "realhw"))
            except (OSError, subprocess.SubprocessError):
                pass

    def verify_install(self) -> list[tuple[bool, str]]:
        cfg: dict[str, Any] | None = None
        checks: list[tuple[bool, str]] = [
            (shutil.which("tmux") is not None, "tmux 可用"),
            (shutil.which("minicom") is not None, "minicom 可用"),
            ((self._plugin_root() / "agent-config.yaml").is_file(), "agent-config.yaml 存在"),
            ((self._plugin_root() / "testbed.yaml.example").is_file(), "testbed.yaml.example 存在"),
        ]
        try:
            cfg = self._load_cfg()
            exe = core.resolved_exe(cfg)
            checks.append((shutil.which(exe) is not None, f"serialwrap CLI 可執行（{exe}）"))
            usbipd = str(cfg.get("usbipd_exe", ""))
            checks.append((bool(usbipd) and Path(usbipd).exists(), f"usbipd 存在（{usbipd or '未設定'}）"))
            checks.append((bool(cfg.get("boards")), "testbed 至少一塊板"))
        except Exception as exc:
            checks.append((False, f"testbed 載入失敗：{exc!r}"))
        try:
            count = len(core.load_registry())
            checks.append((count >= 29, f"realhw registry 可載入（{count} cases）"))
        except Exception as exc:
            checks.append((False, f"realhw 載入失敗：{exc!r}"))
        return checks

    def _check_summary_counts(self) -> str | None:
        """N3：在 runner 收尾核對五類加總是否等於案例總數；不符回傳錯誤說明，由 runner 中止整場。"""
        core.ensure_realhw_importable()
        from realhw import harness

        try:
            harness.build_run_summary(
                self.run_results,
                self.excluded_cases,
                total_cases=self.expected_total,
            )
        except harness.SummaryCountMismatchError as exc:
            return str(exc)
        return None

    def _write_all_excluded_report(self, context: Any) -> None:
        """N5：所有案例皆被排除（cases 為空）時，仍寫出標示 FAIL 與排除清單的 plugin 報告。"""
        core.ensure_realhw_importable()
        from realhw import harness

        ts = self.run_meta.get("started_at") or dt.datetime.now().strftime("%y%m%d-%H%M%S")
        report_dir = Path.home() / "b-log" / "realhw-reports" / f"tp-{ts}"
        meta = dict(self.run_meta)
        meta["run_id"] = str(getattr(context, "run_id", "") or "")
        meta["run_status"] = "all_excluded"
        meta["overall"] = "FAIL"
        meta["excluded"] = list(self.excluded_cases)
        try:
            meta["summary"] = harness.build_run_summary(
                [], self.excluded_cases, total_cases=self.expected_total
            )
        except harness.SummaryCountMismatchError:
            # 交由 _check_summary_counts() 觸發 context.stop("summary_count_mismatch")
            return
        harness.write_reports(report_dir, meta, [], {})

    def create_runner(self) -> Any:
        return _ReliabilityRunner(self)

    def create_reporter(self) -> Any:
        from serialwrap_reliability.reporter import ReliabilityReporter

        return ReliabilityReporter(plugin=self)
