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
from testpilot.api import PluginBase, PreparedRun

from serialwrap_reliability import core
from serialwrap_reliability.testbed_loader import testbed_to_cfg


class PreflightRefused(RuntimeError):
    """suite-refuse：preflight 缺項時整場拒跑。"""


# 使用者指定的 testbed 檔（與 serialwrap_regression 同一個變數）；設了就只讀該檔。
TESTBED_ENV = "SW_STAGE3_TESTBED"


class Plugin(PluginBase):
    """serialwrap-reliability：realhw 引擎的 testpilot 前端。"""

    api_version = "1.1"

    def __init__(self) -> None:
        self.run_results: list[tuple[str, Any]] = []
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

    def _testbed_path(self) -> Path:
        """``SW_STAGE3_TESTBED`` 指定的檔 → plugin 目錄的 ``testbed.yaml`` → ``testbed.yaml.example``。"""
        named = os.environ.get(TESTBED_ENV)
        if named:
            return Path(named)
        local = self._plugin_root() / "testbed.yaml"
        return local if local.is_file() else self._plugin_root() / "testbed.yaml.example"

    def discover_cases(self) -> list[dict[str, Any]]:
        return core.build_case_dicts(core.load_registry(), self._load_cfg())

    def prepare_run(self, case_ids: Sequence[str] | None) -> PreparedRun:
        cfg = self._load_cfg()
        preflight = core.run_preflight(cfg)
        self._benchlock_fd = preflight["benchlock_fd"]
        if not preflight["ok"]:
            raise PreflightRefused("preflight 拒跑：" + "；".join(preflight["problems"]))

        self._missing_caps = dict(preflight["missing_caps"])
        requested = {str(case_id).strip() for case_id in (case_ids or []) if str(case_id).strip()}
        discovered = self.discover_cases()
        known = {str(case["id"]) for case in discovered}
        missing = sorted(requested - known)
        if missing:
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
        cases = core.filter_for_run(discovered, requested)
        return PreparedRun(
            cases=cases,
            artifacts={
                "realhw_meta": dict(self.run_meta),
                "missing_caps": dict(self._missing_caps),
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
            "output": (
                f"checkpoint {index}/{total}"
                f"（snapshots={progress['snapshots_seen']}，finished={progress['finished']}）"
            ),
            "captured": {"progress": progress},
            "timing": time.monotonic() - started,
        }

    def evaluate(self, case: dict[str, Any], results: dict[str, Any]) -> bool:
        case_id = str(case.get("id", "?"))
        raw_attempt = case.get("_attempt_index", 1)
        attempt_index = raw_attempt if isinstance(raw_attempt, int) and not isinstance(raw_attempt, bool) and raw_attempt >= 1 else 1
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
                case["_last_failure"] = {
                    "case_id": case_id,
                    "attempt_index": attempt_index,
                    "category": "",
                    "reason_code": "adapter_no_result",
                    "comment": "execute_step 未產出 realhw 結果",
                    "evidence": [],
                }
                return False

        payload = core.failure_payload(result_dict)
        if payload is None:
            return True
        case["_last_failure"] = {
            **payload,
            "case_id": case_id,
            "attempt_index": attempt_index,
        }
        return False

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

    def capture_dut_firmware_version(self, config: Any, cases: list[dict[str, Any]]) -> dict[str, Any]:
        deployed = str(self.run_meta.get("version", "")).strip()
        return {"git": deployed} if deployed else {}

    def create_reporter(self) -> Any:
        from serialwrap_reliability.reporter import ReliabilityReporter

        return ReliabilityReporter(plugin=self)

    def report_formats(self) -> list[str]:
        return ["md", "json"]
