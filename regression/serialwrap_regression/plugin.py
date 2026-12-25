"""testpilot PluginBase 薄殼——邏輯集中 core.py／preflight.py。

契約要點（reliability 實證）：execute_step 恆 success=True、判決集中 evaluate；
remediation enabled:true 僅作 FailureSnapshot 通道；retry.max_attempts=1。
"""
from __future__ import annotations

import datetime as dt
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Any, Sequence

from testpilot.api import PluginBase, PreparedRun, fail

from serialwrap_regression import core, preflight


class PreflightRefused(RuntimeError):
    """suite-refuse：preflight 缺項（含 #154 版本 gate 與 N1 未解鎖破壞性點名）時整場拒跑。"""


# Stage 3（5B-3）：A/B adapter 傳入的凍結 context 與本側 testbed（P-1、P-2）。
CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
TESTBED_ENV = "SW_STAGE3_TESTBED"
# T6-2 RS-2：A/B 本側的隨機標記（16 個小寫十六進位字元）。
RESOURCE_TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
_RESOURCE_TAG_RE = re.compile(r"[0-9a-f]{16}")


class _RegressionRunner:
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
    """serialwrap_regression：已修 bug 的實機回歸 plugin。"""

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
        self.resolved_exe: str | None = None

    @property
    def name(self) -> str:
        return "serialwrap_regression"

    @property
    def version(self) -> str:
        return "0.1.0"

    def execution_policy(self, case: dict[str, Any]) -> dict[str, Any]:
        return {"mode": "sequential", "max_concurrency": 1}

    def _plugin_root(self) -> Path:
        return Path(getattr(self, "plugin_root", Path(__file__).resolve().parent))

    def _load_cfg(self) -> dict[str, Any]:
        """P-2：設了 ``SW_STAGE3_TESTBED`` 就只讀該檔；設了 context 卻沒設 testbed → ``PreflightRefused``。

        兩者都沒設時照既往讀 plugin 目錄（A/B 執行不得讀到 repo 內的本機覆寫檔）。
        """
        if self._cfg is None:
            testbed = os.environ.get(TESTBED_ENV)
            if testbed:
                self._cfg = core.load_testbed(Path(testbed), exact=True)
            elif os.environ.get(CONTEXT_ENV):
                raise PreflightRefused(f"{CONTEXT_ENV} 已設定但缺少 {TESTBED_ENV}")
            else:
                self._cfg = core.load_testbed(self._plugin_root() / "testbed.yaml.example")
        return self._cfg

    @staticmethod
    def _resource_tag() -> str | None:
        """RS-2：本側的資源標記；沒設回 None（名稱照舊）。設了但格式不符 → ``PreflightRefused``。"""
        raw = os.environ.get(RESOURCE_TAG_ENV)
        if raw is None:
            return None
        if not _RESOURCE_TAG_RE.fullmatch(raw):
            raise PreflightRefused(f"{RESOURCE_TAG_ENV} 格式無效")
        return raw

    @staticmethod
    def _stage3_context() -> dict[str, Any] | None:
        """P-1：設了 ``SW_STAGE3_RUN_CONTEXT`` 就驗證凍結 context；不合法 → ``PreflightRefused``（訊息只含型別名）。"""
        core.ensure_realhw_importable()
        from realhw import harness as realhw_harness

        try:
            return realhw_harness.load_stage3_context()
        except realhw_harness.Stage3ContextError as exc:
            error = exc.args[0] if exc.args else "Stage3ContextError"
        raise PreflightRefused(f"{CONTEXT_ENV} 無效（{error}）")

    def discover_cases(self) -> list[dict[str, Any]]:
        return core.build_case_dicts(core.load_registry(), self._load_cfg())

    def prepare_run(self, case_ids: Sequence[str] | None) -> PreparedRun:
        self.run_results = []
        self.excluded_cases = []
        self.expected_total = 0
        self._broken_by = None
        self.ctx = None
        self._resource_tag()  # RS-2：格式不符時在取 bench lock 之前就拒跑
        stage3_context = self._stage3_context()
        cfg = self._load_cfg()
        pf = preflight.run_preflight(cfg)
        self._benchlock_fd = pf["benchlock_fd"]
        if not pf["ok"]:
            self._release_benchlock()
            raise PreflightRefused("preflight 拒跑：" + "；".join(pf["problems"]))

        self._missing_caps = dict(pf["missing_caps"])
        requested = {str(cid).strip() for cid in (case_ids or []) if str(cid).strip()}
        discovered = self.discover_cases()
        known = {str(case["id"]) for case in discovered}
        missing = sorted(requested - known)
        if missing:
            self._release_benchlock()
            raise ValueError(f"未知 case id：{','.join(missing)}")

        try:
            cases, excluded = core.partition_for_run(
                discovered,
                requested,
                allow_destructive=bool(cfg.get("allow_destructive")),
                missing_caps=self._missing_caps,
            )
        except core.DestructiveLockedError as exc:
            self._release_benchlock()
            raise PreflightRefused(str(exc)) from None

        from realhw import harness as realhw_harness, preflight as realhw_preflight, subject

        # P-3：保留 resolve 的 cli_identity；P-4：起訖量測都以同一個解析後的 CLI 為對象（終點在 reporter）。
        exe, cli_identity = realhw_preflight.resolve_serialwrap_exe(cfg)
        self.resolved_exe = exe
        # C8：受測 daemon 的身分；設了 candidate_bundle 而與它不同時整場拒跑。
        daemon_subject, refusals, daemon_live = subject.inspect(cfg, exe, pf.get("daemon_status"))
        if refusals:
            self._release_benchlock()
            raise PreflightRefused("preflight 拒跑：" + "；".join(refusals))
        started_at_utc = dt.datetime.now(dt.timezone.utc).isoformat()
        deployed_start = realhw_harness.measure_deployed(exe)
        install = Path(str(deployed_start.get("install_dir") or "")) if deployed_start.get("install_dir") else None
        pid = pf.get("daemon_pid")
        live = [daemon_live] if daemon_live else []

        head = subprocess.run(
            ["git", "-C", str(core.REPO_ROOT), "rev-parse", "--short", "HEAD"],
            check=False,
            capture_output=True,
            text=True,
        ).stdout.strip()
        self.run_meta = {
            "version": str(pf["deployed_version"]).strip(),
            "git": head,
            "tiers": "regression",
            "started_at": dt.datetime.now().strftime("%y%m%d-%H%M%S"),
            "preflight_notes": list(pf["problems"]) + list(pf["notes"]),
            "cross_os_guard": pf.get("cross_os_guard", "unconfigured"),
            "cross_os_detail": pf.get("cross_os_detail"),
            "allow_destructive": bool(cfg.get("allow_destructive")),
            "deployed_content_start": deployed_start,
            "deployed_content_live": live,
            "deployed_content_install": str(install) if install is not None else None,
            "daemon_pid": pid,
            "started_at_utc": started_at_utc,
            "cli_identity": cli_identity,
            "daemon_identity": {
                "pid": pid,
                "version": pf.get("daemon_version"),
                "image_path": daemon_live.get("image_path") if daemon_live else None,
                "image_sha256": daemon_live.get("image_sha256") if daemon_live else None,
            },
            "subject": daemon_subject,
            # P-6（D7 (a)）：L2 安全違規的來源尚未補上，只誠實標記「未檢查」。
            "safety": dict(realhw_harness.SAFETY_NOT_CHECKED),
            "boards": [
                {
                    "com": str(b.get("com", "")),
                    "alias": str(b.get("alias", "")),
                    "serial": str(b.get("serial", "")),
                    "platform": str(b.get("platform", "")),
                }
                for b in cfg.get("boards", [])
            ],
        }
        if stage3_context is not None:
            self.run_meta["stage3_context"] = stage3_context
            # T6-2 EN-3：記自己所在目錄，L2 adapter 核對它就是凍結樹。取模組檔的位置，不用可被覆寫的
            # ``plugin_root`` 屬性；只在 Stage 3 執行（有 context）時寫，平常的報告逐欄不變。
            self.run_meta["plugin_root"] = str(Path(__file__).resolve().parent)
        self.excluded_cases = list(excluded)
        self.expected_total = len(cases) + len(excluded)
        return PreparedRun(
            cases=cases,
            artifacts={
                "regression_meta": dict(self.run_meta),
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
            tag = self._resource_tag()
            name = f"tp-{ts}" if tag is None else f"tp-{ts}-{tag}"
            report_dir = Path.home() / "b-log" / "regression-reports" / name
            self.ctx = core.build_ctx(self._load_cfg(), report_dir)
        return True

    def execute_step(self, case: dict[str, Any], step: dict[str, Any], topology: Any) -> dict[str, Any]:
        case_id = str(case.get("id", "?"))
        meta = dict(case.get("metadata") or {})
        started = time.monotonic()
        skip = core.runtime_skip(
            meta,
            self._missing_caps,
            self._broken_by,
            allow_destructive=bool(self._load_cfg().get("allow_destructive")),
        )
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
            "captured": {"regression": core.result_to_dict(result)},
            "timing": time.monotonic() - started,
        }

    def evaluate(self, case: dict[str, Any], results: dict[str, Any]) -> bool:
        result_dict = None
        for step_result in (results.get("steps") or {}).values():
            captured = (step_result or {}).get("captured") or {}
            if "regression" in captured:
                result_dict = captured["regression"]
        if result_dict is None:
            return fail(
                case,
                "Inconclusive",
                "execute_step 未產出 regression 結果",
                reason_code="adapter_no_result",
            )
        spec = core.failure_spec(result_dict)
        if spec is None:
            return True
        result_type, comment, reason_code = spec
        # SKIP 也走 fail(..., "FailEnv", ...)：testpilot 無 Skip 分類，
        # 執行中 SKIP 維持 FailEnv／非 0 結束碼；report.md/json 內仍以 SKIP verdict 呈現。
        return fail(case, result_type, comment, reason_code=reason_code)

    def teardown(self, case: dict[str, Any], topology: Any) -> None:
        if self.ctx is None:
            return
        boards = [str(b["com"]) for b in self.ctx.cfg.get("boards", [])]
        not_ready = core.recover_boards(self.ctx, boards)
        if not_ready and self._broken_by is None:
            self._broken_by = str(case.get("id", "?"))
        core.sweep_tmux(str(self.ctx.cfg.get("tmux_prefix") or "swreg"))

    def verify_install(self) -> list[tuple[bool, str]]:
        checks: list[tuple[bool, str]] = [
            ((self._plugin_root() / "agent-config.yaml").is_file(), "agent-config.yaml 存在"),
            ((self._plugin_root() / "testbed.yaml.example").is_file(), "testbed.yaml.example 存在"),
        ]
        try:
            from realhw import frontends

            cfg = self._load_cfg()
            frontend_ok, frontend_detail = frontends.frontend_capability(cfg)
            checks.append((frontend_ok, f"human frontend 可用（{frontend_detail}）"))
        except Exception as exc:
            checks.append((False, f"human frontend 設定無效：{exc!r}"))
        try:
            cfg = self._load_cfg()
            exe = Path(str(cfg.get("serialwrap_exe", "")))
            checks.append((exe.is_file(), f"pinned serialwrap 存在（{exe}）"))
            checks.append((bool(cfg.get("boards")), "testbed 至少一塊板"))
        except Exception as exc:
            checks.append((False, f"testbed 載入失敗：{exc!r}"))
        try:
            count = len(core.load_registry())
            checks.append((count >= 10, f"regression registry 可載入（{count} cases）"))
        except Exception as exc:
            checks.append((False, f"registry 載入失敗：{exc!r}"))
        return checks

    def _check_summary_counts(self) -> str | None:
        """N3：在 runner 收尾核對五類加總是否等於案例總數；不符回傳錯誤說明，由 runner 中止整場。"""
        core.ensure_realhw_importable()
        from realhw import harness as rh

        try:
            rh.build_run_summary(
                self.run_results,
                self.excluded_cases,
                total_cases=self.expected_total,
            )
        except rh.SummaryCountMismatchError as exc:
            return str(exc)
        return None

    def _write_all_excluded_report(self, context: Any) -> None:
        """N5：所有案例皆被排除（cases 為空）時，仍寫出標示 FAIL 與排除清單的 plugin 報告。"""
        from types import SimpleNamespace

        core.ensure_realhw_importable()
        from realhw import harness as rh

        if self.ctx is None:
            ts = self.run_meta.get("started_at") or dt.datetime.now().strftime("%y%m%d-%H%M%S")
            tag = self._resource_tag()
            name = f"tp-{ts}" if tag is None else f"tp-{ts}-{tag}"
            report_dir = Path.home() / "b-log" / "regression-reports" / name
            self.ctx = core.build_ctx(self._load_cfg(), report_dir)
        run_stub = SimpleNamespace(
            run_id=str(getattr(context, "run_id", "") or ""),
            status="all_excluded",
            artifact_dir=Path(getattr(context, "artifact_dir", self.ctx.report_dir)),
            artifacts={
                "regression_meta": dict(self.run_meta),
                "excluded": list(self.excluded_cases),
                "expected_total": self.expected_total,
            },
            cases=[],
        )
        try:
            self.create_reporter().build_reports(run_stub)
        except rh.SummaryCountMismatchError:
            # 加總異常交由 _check_summary_counts() 觸發 context.stop("summary_count_mismatch")
            return

    def create_runner(self) -> Any:
        return _RegressionRunner(self)

    def create_reporter(self) -> Any:
        from serialwrap_regression.reporter import RegressionReporter

        return RegressionReporter(plugin=self)
