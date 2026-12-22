#!/usr/bin/env python3
"""serialwrap 功能測試執行器。

讀取 YAML test case，啟動 daemon + fake target，
依序執行步驟並驗證期望結果。

用法::

    python3 func-test/runner.py                              # 全部
    python3 func-test/runner.py --category state-machine     # 分類
    python3 func-test/runner.py --case sm-01-attach-to-ready # 單一
    python3 func-test/runner.py --repeat 10 --case rc-01-*   # 重複
    python3 func-test/runner.py --list                       # 列表
    python3 func-test/runner.py --verbose                    # 詳細
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import json
import os
import pathlib
import platform
import re
import subprocess
import sys
import threading
import time
import uuid
from datetime import datetime, timezone
from typing import Any, Callable, NamedTuple

# 確保能 import 本地 lib
FUNC_TEST_DIR = pathlib.Path(__file__).resolve().parent
ROOT_DIR = FUNC_TEST_DIR.parent
sys.path.insert(0, str(FUNC_TEST_DIR))
if str(ROOT_DIR) not in sys.path:
    sys.path.insert(0, str(ROOT_DIR))

from lib.bridge_session import WireTail
from lib.cli_client import cli_call_tags, cli_run
from lib.console_client import (
    ConsoleHandle,
    TelnetConsole,
    console_read,
    console_write,
)
from lib.correlation import CorrelationLog
from lib.daemon_harness import (
    DaemonHarness,
    HarnessConfig,
    StepError,
    resolve_cli_command,
    resolve_cli_exe,
    resolve_daemon_argv,
)
from lib.expect_engine import check_expect
from lib import evidence_log, scenario_actions
from lib.target_config import TargetConfig
from lib.yaml_loader import TestCase, discover_test_cases

INVARIANT_ENFORCERS: dict[str, tuple[str, ...]] = {
    "zero_tx_on_reject": ("assert_zero_tx",),
    "no_forbidden_interleave": ("assert_wire_contiguous",),
    "no_stale_context_replay": ("assert_wire_absent",),
    "no_reopen_before_handoff": ("assert_peer_closed", "hold_endpoint"),
    "no_auto_resend": ("assert_command_resolved", "assert_wire_contiguous"),
    "insufficient_evidence_not_pass": ("assert_compare", "assert_wal_meta", "assert_zero_tx"),
}

BRIDGE_ONLY_ACTIONS: frozenset[str] = frozenset({
    "op_begin",
    "op_end",
    "bridge_control",
    "dut_control",
    "wait_wire_marker",
    "assert_zero_tx",
    "assert_wire_contiguous",
    "assert_compare",
    "wal_control",
    "assert_wal_meta",
    "assert_wal_marker",
    "assert_command_resolved",
    "assert_wire_absent",
    "assert_peer_closed",
    "hold_endpoint",
    "release_endpoint",
})

TERMINAL_COMMAND_STATUSES: frozenset[str] = frozenset({
    "done",
    "error",
    "canceled",
    "interactive",
    "pending_human",
})


class PollSpec(NamedTuple):
    """輪詢呼叫點的宣告（Stage 3 機制設計 r4 §2.② BR-F1／BR-F2）。

    - `key`：呼叫點的固定名稱；`attempt`：本次是該呼叫點的第幾次嘗試（0 起算）；
    - `until(response) -> bool`：依這一筆回應判定迴圈是否結束。真表示依這筆回應離開迴圈，之後 handler
      判步驟成功或失敗都一樣算；因期限到而離開的迴圈不經過 `until`，這時沒有任何一列為 final。

    `_step_*` 迴圈內的 `_cli` 一律帶 `poll=PollSpec(...)`，迴圈外的不得帶（T-21a 以 AST 守門）。
    `_cli` 回傳 `(result, final)`，handler 只依回傳的 `final` 離開迴圈，不另外重算條件。
    以 NamedTuple 定義（不用 dataclass）：測試以 `spec_from_file_location` 載入本檔而不登記 `sys.modules`，
    dataclass 解析字串註記時會失敗。
    """

    key: str
    attempt: int
    until: Callable[[dict[str, Any]], bool]


# `_exec_step` 的 parent_op_id 預設：沿用目前執行緒 op 脈絡的 parent_op_id（巢狀 repeat／assert_any 等）
_INHERIT_PARENT: Any = object()


def _submit_cmd_origin(result: Any) -> str | None:
    """`op_kind=submit` 列的 `cmd_origin`：回應為物件、`ok` 為真且 `cmd_id` 為非空字串時取該值，否則 None。"""
    if not isinstance(result, dict) or result.get("ok") is not True:
        return None
    cmd_id = result.get("cmd_id")
    return cmd_id if isinstance(cmd_id, str) and cmd_id else None


def parse_input_raw(value: str) -> bytes:
    """將 YAML 字串依 Latin-1 byte 範圍編碼。"""
    try:
        return bytes(ord(char) for char in value)
    except (TypeError, ValueError) as exc:
        raise StepError("input_raw 只接受 U+0000 至 U+00FF 字元") from exc


def check_wal_tx_contains_raw(
    records: list[dict[str, Any]],
    expected: str | list[str],
    *,
    tx_source_prefix: str | None = None,
) -> bool:
    """檢查符合來源前綴的 TX payload 串流是否包含全部指定 bytes。"""
    needles = [expected] if isinstance(expected, str) else expected
    chunks: list[bytes] = []
    for record in records:
        if record.get("dir") != "TX":
            continue
        if tx_source_prefix is not None and not str(record.get("source", "")).startswith(tx_source_prefix):
            continue
        value = record.get("payload_b64")
        if isinstance(value, str):
            try:
                chunks.append(base64.b64decode(value, validate=True))
            except (ValueError, TypeError):
                continue
        elif isinstance(record.get("payload"), str):
            chunks.append(record["payload"].encode("utf-8"))
    stream = b"".join(chunks)
    try:
        return all(parse_input_raw(item) in stream for item in needles)
    except StepError:
        return False


# 歸檔檔名（同 `realhw/wal_oracle.py`）：`<時間戳>`，同一秒再輪替時依序加 `.1`、`.2`…
_WAL_ARCHIVE_RE = re.compile(r"raw\.wal\.ndjson\.(\d{8}-\d{6})(?:\.(\d+))?")


def read_wal_records(wal_dir: pathlib.Path, com: str, *, limit: int = 10000) -> list[dict[str, Any]]:
    """直接讀 WAL 檔，組成與 `log tail-raw --selector <com> --from-seq 0 --limit <limit>` 同義的記錄清單。

    取 `com` 相符且 `seq > 0` 的列，超過上限時留最舊的 `limit` 筆。與 `tail-raw` 不同處：

    - 含輪替檔，依（時間戳, 碰撞後綴整數）排在現行檔之前；`tail-raw` 只讀現行檔。
      檔名不符歸檔格式的旁系檔案（`.lock`、`.bak`…）不是證據，不讀。
    - 任何一行解析不了（含寫到一半的最後一行）即拋 `StepError`；`tail-raw` 會跳過。
    - 目錄不存在、沒有 WAL 檔、讀取失敗、沒有該 COM 的記錄也拋 `StepError`。

    行尾只認 `\\n`（容許 `\\r\\n`）：`str.splitlines()` 會在 U+2028 等字元切開合法的 JSON。
    """
    if not wal_dir.is_dir():
        raise StepError(f"WAL 目錄不存在: {wal_dir}")
    archives: list[tuple[str, int, pathlib.Path]] = []
    for path in wal_dir.glob("raw.wal.ndjson.*"):
        match = _WAL_ARCHIVE_RE.fullmatch(path.name)
        if match:
            archives.append((match.group(1), int(match.group(2) or 0), path))
    paths = [path for _, _, path in sorted(archives)]
    current = wal_dir / "raw.wal.ndjson"
    if current.exists():
        paths.append(current)
    if not paths:
        raise StepError(f"WAL 目錄沒有 raw.wal.ndjson 檔: {wal_dir}")

    records: list[dict[str, Any]] = []
    for path in paths:
        try:
            data = path.read_bytes()
        except OSError as exc:
            raise StepError(f"WAL 讀取失敗: {path.name}: {exc}") from exc
        for number, line in enumerate(data.split(b"\n"), start=1):
            line = line.rstrip(b"\r")
            if not line:
                continue
            try:
                row = json.loads(line.decode("utf-8"))
            except ValueError as exc:  # JSONDecodeError 與 UnicodeDecodeError
                raise StepError(f"WAL JSON 損壞: {path.name} 第 {number} 行: {exc}") from exc
            if not isinstance(row, dict) or not isinstance(row.get("seq"), int):
                raise StepError(f"WAL JSON 損壞: {path.name} 第 {number} 行不是含整數 seq 的物件")
            if row.get("com") == com and row["seq"] > 0:
                records.append(row)
    if not records:
        raise StepError(f"WAL 中沒有 {com} 的紀錄: {wal_dir}")
    return records[:limit]


def compute_has_interactive(consoles: list[dict[str, Any]]) -> bool:
    """依 console-list 的 interactive_owner 欄位計算互動 ownership。"""
    return any(row.get("interactive_owner") is True for row in consoles)


def resolve_secrets_from_env_file(
    env_files: dict[str, str], spec: dict[str, Any]
) -> list[bytes]:
    """只從案例內的 env file 解析比較器遮罩值，不讀 runner process 環境。"""
    filename = spec.get("file")
    keys = spec.get("keys") or []
    content = env_files.get(str(filename))
    if content is None:
        raise StepError(f"找不到案例 env file：{filename}")
    parsed: dict[str, str] = {}
    for line in content.splitlines():
        match = re.match(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$", line)
        if not match or match.group(1).startswith("#"):
            continue
        value = match.group(2)
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        parsed[match.group(1)] = value
    secrets: list[bytes] = []
    for key in keys:
        value = parsed.get(str(key))
        if not value:
            raise StepError(f"案例 env file 缺少非空機密欄位：{key}")
        secrets.append(value.encode("utf-8"))
    return secrets


def resolve_secrets_from_env(names: list[str] | tuple[str, ...]) -> list[bytes]:
    """解析 bridge.secrets_from_env 列出的環境變數遮罩值。"""
    return [value.encode("utf-8") for name in names if (value := os.environ.get(str(name)))]


def evaluate_bridge_eligibility(report_path: pathlib.Path | str | None) -> tuple[str, bool]:
    """以 Task 8 的正式資格判定核對自測、核准 revision、平台與工具樹。"""
    if report_path is None:
        return "INSUFFICIENT_EVIDENCE", False
    try:
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge.identity import tool_tree_sha256
        from uart_stdio_bridge.selftest.runner import is_qualified, load_approved_revision

        report = json.loads(pathlib.Path(report_path).read_text(encoding="utf-8"))
        approved = load_approved_revision()
        qualified = is_qualified(
            report,
            endpoint="win-serial" if os.name == "nt" else "posix-pty",
            tool_tree_sha256=tool_tree_sha256(),
            platform_os=platform.system(),
            approved=approved,
        )
        return ("PASS", True) if qualified else ("INSUFFICIENT_EVIDENCE", False)
    except Exception:
        return "INSUFFICIENT_EVIDENCE", False


def host_platform() -> str:
    """step 的 `platforms` 比對用本機平台（windows／linux）；與 DUT 平台（target.platform）無關。"""
    return "windows" if os.name == "nt" else "linux"


def compute_gate_eligible(
    *,
    mode: str,
    bridge_eligible: bool,
    cases_frozen: bool,
    settle_failure: str | None,
    shutdown_failure: str | None,
    compare_mode: str,
    comparison_verdict: str | None,
    assert_steps_passed: int,
    not_applicable_steps: list[dict[str, Any]],
    ok: bool,
) -> bool:
    """bridge 結果的 gate_eligible（計畫 03 §15.5／I10）。

    共同條件：bridge 模式、自測資格、case 已凍結、settle 與 bridge 關閉皆無失敗、
    且沒有任何 not_applicable 段（不適用於本平台的段一律不計 PASS，也不得計入資格）。
    - compare 非 none：比較器 verdict 必須為 PASS（既有規則）。
    - compare none（l15-wal-interference）：沒有比較器證據；資格改以「所有斷言步驟 PASS」定義：
      ok（無 StepError）、至少一個 assert_* 步驟實際執行並通過。
    """
    if mode != "bridge" or not bridge_eligible or not cases_frozen:
        return False
    if settle_failure is not None or shutdown_failure is not None:
        return False
    if not_applicable_steps:
        return False
    if compare_mode == "none":
        return bool(ok) and assert_steps_passed >= 1
    return comparison_verdict == "PASS"


def _scrub_sensitive(value: Any, secrets: tuple[str, ...] = ()) -> Any:
    """遞迴移除原始 payload 欄位與遮罩報告內的機密字串。"""
    sensitive_names = {"payload_b64", "token", "secret", "password", "raw_payload"}
    if isinstance(value, dict):
        return {
            key: _scrub_sensitive(item, secrets)
            for key, item in value.items()
            if str(key).lower() not in sensitive_names
        }
    if isinstance(value, list):
        return [_scrub_sensitive(item, secrets) for item in value]
    if isinstance(value, tuple):
        return [_scrub_sensitive(item, secrets) for item in value]
    if isinstance(value, str):
        result = value
        for secret in secrets:
            if secret:
                result = result.replace(secret, "[REDACTED]")
        return result
    return value


def create_test_report(
    *,
    results: list[dict[str, Any]],
    comparison: dict[str, Any] | None = None,
    secrets: tuple[str, ...] = (),
) -> dict[str, Any]:
    """建立不包含 payload 或案例機密的單次 func-test 報告。"""
    return _scrub_sensitive({
        "schema_version": "func-test-report.v1",
        "created_at": datetime.now(timezone.utc).isoformat(),
        "results": results,
        "comparison": comparison,
    }, secrets)


def build_summary_report(
    results: list[dict[str, Any]],
    *,
    independent_cases: list[str] | None = None,
    started_at: str | None = None,
    complete: bool = False,
) -> dict[str, Any]:
    """將獨立案例數與各模式的執行統計分開計算。

    `complete` 僅在全部案例結束後的最後一次寫出時為 True；每案中途寫出的部分報告為 False，
    stage1a_gate 對非 True 的報告判為證據不足（逾時或崩潰留下的部分報告不得與完整報告等同）。
    """
    modes: dict[str, dict[str, int]] = {}
    for mode in ("pty", "bridge"):
        selected = [item for item in results if item.get("mode") == mode]
        modes[mode] = {
            "runs": len(selected),
            "pass": sum(item.get("verdict") == "PASS" for item in selected),
            "fail": sum(item.get("verdict") == "FAIL" for item in selected),
            "insufficient": sum(item.get("verdict") == "INSUFFICIENT_EVIDENCE" for item in selected),
            "skip": sum(item.get("verdict") == "SKIP" for item in selected),
        }
    case_ids = independent_cases if independent_cases is not None else [str(r.get("case_id")) for r in results]
    return {
        "schema_version": "func-test-report.v1",
        "started_at": started_at or datetime.now(timezone.utc).isoformat(),
        "complete": bool(complete),
        "modes": modes,
        "independent_cases": len(set(case_ids)),
        "results": results,
    }


# 未解析樣板的形式：裸 {var} 或 {var.field}（前面不得緊接 $），以及誤加 $ 前綴的點號形式 ${var.field}。
# 不匹配 ${NAME}（NAME 為不含點號的識別字，如 DUT 端 ${HOME}、${A:-b}），那是字面字串、須原樣送出，不是樣板；
# 點號不是合法 shell 識別字，因此 ${var.field} 必為 harness 樣板，仍須 fail-closed。
_UNRESOLVED_TEMPLATE_RE = re.compile(r"(?<!\$)\{[a-zA-Z0-9_.]+\}|\$\{[a-zA-Z0-9_.]*\.[a-zA-Z0-9_.]*\}")
# ${NAME}（不含點號）僅在 NAME 為本案例宣告的 save_as 名稱時仍視為未解析樣板（審查 sol 7：避免未就緒變數被靜默當字面字串送出）。
_SHELL_BRACE_NAME_RE = re.compile(r"\$\{([a-zA-Z0-9_]+)\}")


def _declared_save_as_names(tc: Any) -> frozenset[str]:
    """案例宣告的全部 save_as 名稱（``_SHELL_BRACE_NAME_RE`` 命中時的樣板判定依據）。"""
    steps = getattr(tc, "steps", None) or []
    return frozenset(str(step["save_as"]) for step in steps if isinstance(step, dict) and step.get("save_as"))


class TestRunner:
    """執行單一 TestCase 的引擎。"""

    def __init__(
        self,
        tc: TestCase,
        *,
        verbose: bool = False,
        mode: str = "pty",
        report_dir: pathlib.Path | None = None,
        run_index: int = 0,
        selftest_report: pathlib.Path | None = None,
        dut_mode: str = "local-process",
        dut_image: str | None = None,
        daemon_com: str | None = None,
        bridge_com: str | None = None,
        transport_mode: str = "virtual_pty",
        stage3_context: dict[str, Any] | None = None,
    ) -> None:
        self.tc = tc
        self.verbose = verbose
        self.mode = mode
        self.report_root = report_dir or (pathlib.Path.home() / "b-log" / "func-test-reports" / time.strftime("%y%m%d-%H%M%S"))
        self.run_index = run_index
        self.selftest_report = selftest_report
        self.dut_mode = dut_mode
        self.dut_image = dut_image
        self.daemon_com = daemon_com
        self.bridge_com = bridge_com
        self.transport_mode = transport_mode
        self.stage3_context = stage3_context
        self.harness: DaemonHarness | None = None
        self.variables: dict[str, Any] = {}
        self.console_handles: dict[str, ConsoleHandle | TelnetConsole] = {}
        self.run_dir = self.report_root / tc.name / mode / str(run_index)
        self.run_id = uuid.uuid4().hex
        self.correlation: CorrelationLog | None = None
        self.last_result: dict[str, Any] = {}
        self.comparison: dict[str, Any] | None = None
        self._bridge_eligible = mode != "bridge"
        self._ops: dict[str, dict[str, Any]] = {}
        self._held_endpoints: dict[str, dict[str, Any]] = {}
        self._external_holders: dict[str, scenario_actions.ExternalHolder] = {}
        self._corr_records: list[dict[str, Any]] = []
        self._bridge_tool: dict[str, Any] = {}
        self._secrets: list[bytes] = []
        self._deployed_start: dict[str, Any] = {}
        self._deployed_end: dict[str, Any] = {}
        self._live_daemon: list[dict[str, Any]] = []
        self._daemon_device_path: str | None = None
        self._settle_failure: str | None = None
        self._bridge_shutdown_failure: str | None = None
        self._cases_yaml_digest: str | None = None
        self._cases_frozen = False
        # S1X：step 的 `platforms` 不適用於本機時記為 not_applicable（不執行、不計 PASS、不計資格）。
        self._not_applicable_steps: list[dict[str, Any]] = []
        self._assert_steps_passed = 0
        # harness 關閉失敗（證據完整性不明）與關閉階段的診斷；寫入該案結果，不改寫案例本身的判定訊息。
        self._harness_stop_failure: str | None = None
        self._harness_diagnostics: list[dict[str, Any]] = []
        # 執行緒區域的 op 脈絡（BR-F1）：_exec_step 設定，_cli 讀取後寫進 cli.ndjson；parallel 子執行緒各自一份
        self._op_local = threading.local()

    def run(self) -> tuple[bool, str]:
        """執行測試，回傳 (通過, 訊息)。"""
        self.run_dir.mkdir(parents=True, exist_ok=True)
        self._cases_yaml_digest, self._cases_frozen = self._acceptance_cases_info()
        self.variables = {"python": sys.executable, "run": {"root": ""}}
        if self.mode == "pty" and self.tc.bridge.get("only"):
            self.last_result = self._result("SKIP", "案例僅適用於 bridge 模式 (bridge.only=true)")
            self._write_manifest(None, None)
            return True, self.last_result["message"]
        if self.mode == "bridge":
            if self.selftest_report is not None:
                eligibility, self._bridge_eligible = evaluate_bridge_eligibility(self.selftest_report)
                if not self._bridge_eligible:
                    self.last_result = self._result(eligibility, "bridge 自測報告未通過核准 revision 與工具樹資格檢查")
                    self._write_manifest(None, None)
                    return False, self.last_result["message"]
            elif self.tc.scenario is not None:
                self._bridge_eligible = True

        target_cfg = TargetConfig.from_yaml(self.tc.target)
        cli_exe = resolve_cli_exe()
        cli_argv = resolve_cli_command()
        daemon_argv = resolve_daemon_argv()
        from lib.artifact_identity import collect_artifacts
        from realhw import deployed_content
        self._deployed_start = deployed_content.measure(cli_exe[0], daemon_argv=daemon_argv)
        self._bridge_tool = self._tool_identity()
        if self.tc.bridge.get("secrets_from_env_file"):
            self._secrets = resolve_secrets_from_env_file(self.tc.env_files, self.tc.bridge["secrets_from_env_file"])
        if self.tc.bridge.get("secrets_from_env"):
            self._secrets.extend(resolve_secrets_from_env(self.tc.bridge["secrets_from_env"]))

        dut_plan = None
        plan_src = self.tc.target.get("plan")
        if plan_src is not None:
            if not isinstance(plan_src, dict) or plan_src.get("schema_version") != "dut-plan.v1":
                raise StepError("target.plan 格式錯誤，必須包含 schema_version='dut-plan.v1'")
            dut_plan = plan_src
        elif self.tc.scenario is not None:
            if self.tc.scenario.get("plan"):
                dut_plan = self.tc.scenario.get("plan")
            elif self.tc.scenario.get("triggers"):
                dut_plan = {
                    "schema_version": "dut-plan.v1",
                    "seed": self.tc.scenario.get("seed", 0),
                    "triggers": self.tc.scenario.get("triggers"),
                }
            elif self.tc.scenario.get("schema_version") == "dut-plan.v1":
                dut_plan = self.tc.scenario

        harness_cfg = HarnessConfig(
            target_config=target_cfg,
            profile_overrides=self.tc.profile,
            env_files=self.tc.env_files,
            mode=self.mode,
            dut_mode=self.dut_mode,
            dut_plan=dut_plan,
            dut_image=self.dut_image,
            evidence_dir=self.run_dir,
            run_id=self.run_id,
            case_id=self.tc.name,
            daemon_com=self.daemon_com,
            bridge_com=self.bridge_com,
            transport_mode=self.transport_mode,
            bridge_run_args=tuple(self.tc.bridge.get("run_args") or ()),
        )
        self.harness = DaemonHarness(harness_cfg)
        if self.mode == "bridge":
            self.correlation = self._new_correlation()
        try:
            pre_steps = list(getattr(self.tc, "pre_daemon_steps", None) or [])
            if pre_steps:
                self.harness.start(before_daemon=lambda: self._run_pre_daemon_steps(pre_steps))
            else:
                self.harness.start()
            self.variables["run"]["root"] = str(self.harness.root)
            self._daemon_device_path = self.daemon_com or str(self.harness.root / "by-id" / "fake-uart0")
            self._capture_live_daemon()
            # 執行步驟
            for i, step in enumerate(self.tc.steps):
                self._exec_step(step, step_idx=i)
            self._settle_marker("__settle_end__", len(self.tc.steps))
            ok = True
            message = "OK"
        except StepError as exc:
            ok = False
            message = str(exc)
        except Exception as exc:
            ok = False
            message = f"未預期例外: {type(exc).__name__}: {exc}"
        finally:
            # 釋放殘留端點
            for key in list(self._held_endpoints.keys()):
                self._release_held_endpoint(key)
            # 釋放殘留外部持有子行程（external_open 未配對 external_close 時）
            for key in list(self._external_holders.keys()):
                self._close_external_holder(key, step_idx=-1, strict=False)
            # 清理 console handles
            for handle in self.console_handles.values():
                handle.close_fd()
            self.console_handles.clear()
            if self.correlation is not None:
                self.correlation.close()
                self.correlation = None
            if self.harness is not None:
                try:
                    self.harness.stop()
                except Exception as exc:
                    # daemon 未確認結束、WAL 複本失敗等：證據完整性不明，於下方判為 INSUFFICIENT_EVIDENCE。
                    self._harness_stop_failure = f"{type(exc).__name__}: {exc}"
                self._harness_diagnostics.extend(
                    dict(item) for item in (getattr(self.harness, "cleanup_diagnostics", None) or [])
                )
                stop_result = getattr(self.harness, "bridge_stop_result", None)
                if self.mode == "bridge" and stop_result is not None:
                    if (
                        stop_result.get("exit_code") != 0
                        or stop_result.get("closed_cleanly") is not True
                        or stop_result.get("failure") is not None
                    ):
                        self._bridge_shutdown_failure = (
                            "bridge 關閉證據無效："
                            f"exit_code={stop_result.get('exit_code')}, "
                            f"closed_cleanly={stop_result.get('closed_cleanly')}, "
                            f"failure={stop_result.get('failure')}"
                        )
            self._deployed_end = deployed_content.measure(cli_exe[0], daemon_argv=daemon_argv)

        # 量測動作（measure_rpc_latency／measure_event_latency）只寫入量測欄位、不帶 verdict；
        # 先取出，避免被當成「無 verdict 的 comparison」而判 INSUFFICIENT_EVIDENCE。
        measurements = self._take_measurements()
        if self._harness_stop_failure is not None:
            # 關閉失敗的案例不得 PASS／gate_eligible；原本已 FAIL 者保留其判定與訊息，失敗原因僅記入診斷。
            self._harness_diagnostics.append({"kind": "harness_stop_failed", "error": self._harness_stop_failure})
            if ok:
                ok = False
                message = f"INSUFFICIENT_EVIDENCE: harness 關閉失敗（證據完整性不明）：{self._harness_stop_failure}"

        if self.mode == "bridge" and ok:
            compare_mode = self.tc.bridge.get("compare", "none")
            if compare_mode != "none":
                self.comparison = self._compare_evidence(str(compare_mode))
                verdict = self.comparison.get("verdict", "INSUFFICIENT_EVIDENCE")
                if verdict != "PASS":
                    ok = False
                    message = f"bridge comparison {verdict}: {self.comparison.get('reasons', [])}"
        self._store_measurements(measurements)

        if self._bridge_shutdown_failure:
            ok = False
            message = self._bridge_shutdown_failure
        elif self._settle_failure:
            ok = False
            message = self._settle_failure
        elif ok and self._not_applicable_steps:
            message = f"not_applicable 段不計 PASS（不適用於 {host_platform()}）：{[s['step'] for s in self._not_applicable_steps]}"
        verdict = self._final_verdict(ok=ok, message=message)
        eligibility_kwargs = dict(
            mode=self.mode,
            bridge_eligible=self._bridge_eligible,
            cases_frozen=self._cases_frozen,
            settle_failure=self._settle_failure,
            shutdown_failure=self._bridge_shutdown_failure or self._harness_stop_failure,
            compare_mode=str(self.tc.bridge.get("compare", "none")),
            comparison_verdict=(self.comparison or {}).get("verdict"),
            assert_steps_passed=self._assert_steps_passed,
            ok=ok,
        )
        gate_eligible = compute_gate_eligible(not_applicable_steps=self._not_applicable_steps, **eligibility_kwargs)
        # na_only_gap：其餘條件皆成立、唯一缺口是 not_applicable 段（gate 據此不把該列視為阻擋）。
        na_only_gap = bool(self._not_applicable_steps) and compute_gate_eligible(
            not_applicable_steps=[], **eligibility_kwargs
        )
        self.last_result = self._result(verdict, message, gate_eligible=gate_eligible, na_only_gap=na_only_gap)
        self._write_manifest(self._artifact_record(collect_artifacts(cli_argv, daemon_argv, ROOT_DIR)), self.comparison)
        return (verdict == "PASS" or verdict == "SKIP"), message

    def _final_verdict(self, *, ok: bool, message: str = "") -> str:
        """保留測試結果與 bridge 證據資格的三態區分。"""
        if not ok:
            if message.startswith("cap_missing:") or "cap_missing:" in message:
                return "SKIP"
            if message.startswith("INSUFFICIENT_EVIDENCE:") or "INSUFFICIENT_EVIDENCE:" in message:
                return "INSUFFICIENT_EVIDENCE"
        if ok and self._not_applicable_steps:
            # not_applicable 段（平台不適用）不得以 PASS 放行（plan 03 l15-wal-interference 段 (c)）。
            return "INSUFFICIENT_EVIDENCE"
        if self.mode != "bridge":
            return "PASS" if ok else "FAIL"
        if not self._bridge_eligible or self._settle_failure or self._bridge_shutdown_failure:
            return "INSUFFICIENT_EVIDENCE"
        if self.comparison is not None:
            comparison_verdict = self.comparison.get("verdict")
            if comparison_verdict == "INSUFFICIENT_EVIDENCE":
                return "INSUFFICIENT_EVIDENCE"
            if comparison_verdict == "FAIL":
                return "FAIL"
            if comparison_verdict != "PASS":
                return "INSUFFICIENT_EVIDENCE"
        return "PASS" if ok else "FAIL"

    def _acceptance_cases_info(self) -> tuple[str | None, bool]:
        """讀取承接清單摘要，只有清單與凍結鎖一致時才允許 gate 資格。"""
        acceptance_dir = ROOT_DIR / "tests" / "acceptance"
        cases_path = acceptance_dir / "cases.yaml"
        lock_path = acceptance_dir / "cases.lock.json"
        if not cases_path.is_file():
            return None, False
        digest = self._sha256(cases_path)
        import yaml

        try:
            cases = yaml.safe_load(cases_path.read_text(encoding="utf-8"))
            lock = json.loads(lock_path.read_text(encoding="utf-8"))
        except (OSError, ValueError, TypeError, yaml.YAMLError):
            return digest, False
        if not isinstance(cases, dict) or not isinstance(lock, dict):
            return digest, False
        revision = cases.get("revision")
        sets = lock.get("sets")
        required_sets = {"stage0", "cli_1A", "cli_1B", "slice_2.1", "slice_2.2", "slice_2.3", "slice_2.4"}
        if (
            type(lock.get("schema_version")) is not int
            or lock.get("schema_version") != 1
            or not isinstance(revision, str)
            or not revision
            or lock.get("cases_revision") != revision
            or not isinstance(sets, dict)
            or not required_sets.issubset(sets)
            or any(
                not isinstance(ids, list)
                or any(not isinstance(case_id, str) for case_id in ids)
                or ids != sorted(set(ids))
                for ids in (sets[key] for key in required_sets)
            )
        ):
            return digest, False
        checker = acceptance_dir / "regen_lock.py"
        if checker.is_file():
            try:
                result = subprocess.run(
                    [sys.executable, str(checker), "--check", "--cases-only"],
                    cwd=ROOT_DIR,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=10.0,
                    check=False,
                )
            except (OSError, subprocess.TimeoutExpired):
                return digest, False
            if result.returncode != 0:
                return digest, False
        return digest, True

    def _result(self, verdict: str, message: str, *, gate_eligible: bool = False, na_only_gap: bool = False) -> dict[str, Any]:
        comparison_verdict = self.comparison.get("verdict") if self.comparison else None
        return {
            "case_id": self.tc.name,
            "mode": self.mode,
            "run_index": self.run_index,
            "verdict": verdict,
            "message": message,
            "evidence_dir": str(self.run_dir),
            "comparison_verdict": comparison_verdict,
            "gate_eligible": gate_eligible,
            # 結構化 not_applicable 段清單（平台不適用、未執行的段）；gate 以此判定缺口是否僅為平台不適用。
            "not_applicable_steps": [dict(step) for step in self._not_applicable_steps],
            "na_only_gap": bool(na_only_gap),
            # 關閉階段的 harness 診斷（臨時目錄殘留、持有者逾時、關閉失敗）；僅供追查，不改變判定欄位以外的內容。
            "harness_diagnostics": [dict(item) for item in self._harness_diagnostics],
        }

    def _new_correlation(self) -> CorrelationLog:
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge.evidence.clock import clock_id

        return CorrelationLog(
            self.run_dir / "correlation.ndjson",
            run_id=self.run_id,
            case_id=self.tc.name,
            clock_id=clock_id(),
        )

    def _tool_identity(self) -> dict[str, Any]:
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge import TOOL_NAME, __version__
        from uart_stdio_bridge.identity import tool_tree_sha256

        return {
            "name": TOOL_NAME,
            "version": __version__,
            "tree_sha256": tool_tree_sha256(),
            "approved": self.mode == "bridge" and self._bridge_eligible,
        }

    def _capture_live_daemon(self) -> None:
        if self.harness is None:
            return
        from realhw.deployed_content import live_daemon

        # 前導呼叫不屬於任何步驟，cli.ndjson 列以 op_id `__preamble__` 標記（BR-F1）
        with self._op_scope(op_id="__preamble__", parent_op_id=None, step_index=None, action=None):
            response = self._cli(["daemon", "status"], timeout=5.0)
        pid = response.get("pid")
        if type(pid) is int:
            install = self._deployed_start.get("install_dir")
            self._live_daemon.append(live_daemon(pid, pathlib.Path(install) if install else None))

    # -- op 脈絡（Stage 3 機制設計 r4 §2.② BR-F1）--

    def _op_context(self) -> dict[str, Any]:
        """目前執行緒的 op 脈絡（op_id、parent_op_id、step_index、action）；不在任何 op 內時為空 dict。"""
        return dict(getattr(self._op_local, "context", None) or {})

    @contextlib.contextmanager
    def _op_scope(self, *, op_id: str, parent_op_id: str | None, step_index: int | None, action: str | None):
        """在目前執行緒設定 op 脈絡，結束時還原外層脈絡（巢狀 repeat、assert_any 等在同一執行緒內）。"""
        previous = getattr(self._op_local, "context", None)
        self._op_local.context = {
            "op_id": op_id,
            "parent_op_id": parent_op_id,
            "step_index": step_index,
            "action": action,
        }
        try:
            yield
        finally:
            self._op_local.context = previous

    def _cli(
        self,
        argv: list[str],
        *,
        timeout: float = 10.0,
        argv_template: list[Any] | None = None,
        poll: PollSpec | None = None,
    ) -> Any:
        """呼叫 CLI 並在 cli.ndjson 落盤一列（BR-F1）。

        - 呼叫前的欄位（op 脈絡、op_kind、cmd_ref、poll.key／attempt、argv_template）經 `tags` 交給 `cli_run`；
          `argv_template` 是 `_expand` 代入前的模板，呼叫端沒有模板時等於 argv（BR-N1）。
        - 回應衍生的 `cmd_origin`（只有 op_kind=submit）與 `poll.final` 由 `annotate` 在落盤前併入同一列。
        - 不帶 `poll` 時回傳回應 dict；帶 `poll` 時回傳 `(result, final)`，`final` 與落盤列的 `poll.final` 相同：
          只有本函式的 `annotate` 實際判定過才可能為真，`annotate` 未被呼叫或失敗時為假。
        - `until` 本身拋出的例外在該列落盤後原樣拋回 handler，與改動前 handler 讀回應時拋出的例外相同。
        """
        assert self.harness is not None
        socket_path = getattr(self.harness, "endpoint", None) or getattr(self.harness, "socket_path", "")
        context = self._op_context()
        tags = cli_call_tags(
            argv,
            op_id=context.get("op_id"),
            parent_op_id=context.get("parent_op_id"),
            step_index=context.get("step_index"),
            action=context.get("action"),
            poll=None if poll is None else {"key": poll.key, "attempt": poll.attempt},
            argv_template=argv_template,
        )
        op_kind = tags["op_kind"]
        decided: dict[str, bool] = {}
        failures: list[Exception] = []

        def annotate(result: dict[str, Any]) -> dict[str, Any]:
            fields: dict[str, Any] = {}
            try:
                if op_kind == "submit":
                    fields["cmd_origin"] = _submit_cmd_origin(result)
                if poll is not None:
                    final = poll.until(result)
                    if type(final) is not bool:
                        raise TypeError(f"PollSpec({poll.key}).until 須回傳 bool，實際為 {type(final).__name__}")
                    fields["poll"] = {"final": final}
            except Exception as exc:
                failures.append(exc)
                raise
            if poll is not None:
                decided["final"] = fields["poll"]["final"]
            return fields

        result = cli_run(
            argv,
            socket_path=socket_path,
            env=self.harness.env,
            timeout=timeout,
            log_path=self.run_dir / "cli.ndjson",
            tags=tags,
            annotate=annotate,
        )
        if failures:
            raise failures[0]
        if poll is None:
            return result
        return result, decided.get("final", False)

    def _bridge_snapshot(self, *, settle: bool) -> dict[str, Any] | None:
        if self.harness is None or getattr(self.harness, "bridge", None) is None:
            return None
        return self.harness.bridge.snapshot(settle=settle)

    def _checkpoint(self) -> pathlib.Path:
        if self.harness and getattr(self.harness, "bridge", None):
            return self.harness.bridge.checkpoint()
        cp_dir = self._evidence_dir_path() / "checkpoints"
        cp_dir.mkdir(parents=True, exist_ok=True)
        cp_id = f"cp-{len(list(cp_dir.glob('*.json'))) + 1}"
        cp_path = cp_dir / f"{cp_id}.json"
        cp_path.write_text(json.dumps({"schema_version": "checkpoint.v1", "checkpoint_id": cp_id}) + "\n", encoding="utf-8")
        return cp_path

    def _wal_dir_path(self) -> pathlib.Path:
        if self.harness and hasattr(self.harness, "wal_dir"):
            return self.harness.wal_dir()
        return self.run_dir / "wal"

    def _evidence_dir_path(self) -> pathlib.Path:
        if self.harness and getattr(self.harness, "evidence_dir", None):
            return pathlib.Path(self.harness.evidence_dir)
        return self.run_dir

    def _bridge_describe(self) -> dict[str, Any]:
        if self.harness and getattr(self.harness, "bridge", None):
            bridge = self.harness.bridge
            if hasattr(bridge, "describe"):
                return bridge.describe()
        return {}

    def _build_compare_inputs(
        self, until_op: str | None = None, checkpoint: pathlib.Path | None = None
    ) -> Any:
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge.compare import CompareInputs

        port_map = {"uart0": (self.tc.target.get("com") or "COM0",)}
        rules = list(self.tc.bridge.get("rules") or [])
        if self._secrets and "secret_tx_unlogged" not in rules:
            rules.append("secret_tx_unlogged")
        return CompareInputs(
            evidence_dir=self._evidence_dir_path(),
            wal_dir=self._wal_dir_path(),
            port_map=port_map,
            rules=tuple(rules),
            secrets=tuple(self._secrets),
            until_op=until_op,
            checkpoint=checkpoint,
        )

    def _load_correlation_records(self) -> list[dict[str, Any]]:
        corr_path = self._evidence_dir_path() / "correlation.ndjson"
        records: list[dict[str, Any]] = []
        if corr_path.is_file():
            for line in corr_path.read_text(encoding="utf-8").splitlines():
                if not line.strip():
                    continue
                try:
                    records.append(json.loads(line))
                except Exception:
                    continue
        return records

    def _load_wire_records(self, checkpoint: pathlib.Path | None = None) -> list[dict[str, Any]]:
        wire_path = self._evidence_dir_path() / "wire.ndjson"
        records: list[dict[str, Any]] = []
        max_wire_len: int | None = None
        max_wire_seq: int | None = None
        if checkpoint and checkpoint.is_file():
            try:
                cp_data = json.loads(checkpoint.read_text(encoding="utf-8"))
                max_wire_len = cp_data.get("wire_len")
                max_wire_seq = cp_data.get("wire_seq")
            except Exception:
                pass

        if wire_path.is_file():
            raw_bytes = wire_path.read_bytes()
            if max_wire_len is not None and max_wire_len <= len(raw_bytes):
                raw_bytes = raw_bytes[:max_wire_len]
            for line in raw_bytes.splitlines():
                if not line.strip():
                    continue
                try:
                    rec = json.loads(line)
                    if max_wire_seq is not None and int(rec.get("seq", 0)) > max_wire_seq:
                        continue
                    records.append(rec)
                except Exception:
                    continue
        return records

    def _count_wire_occurrences(self, needle: bytes, observation: str = "serial_read") -> int:
        evidence_dir = self._evidence_dir_path()
        wire_path = evidence_dir / "wire.ndjson"
        if not wire_path.is_file():
            return 0
        chunks: list[bytes] = []
        for line in wire_path.read_bytes().splitlines():
            if not line.strip():
                continue
            try:
                rec = json.loads(line)
            except Exception:
                continue
            if rec.get("observation") == observation and rec.get("payload_b64"):
                try:
                    chunks.append(base64.b64decode(rec["payload_b64"], validate=True))
                except Exception:
                    pass
        stream = b"".join(chunks)
        if not needle:
            return 0
        count = 0
        start = 0
        while True:
            idx = stream.find(needle, start)
            if idx == -1:
                break
            count += 1
            start = idx + len(needle)
        return count

    def _record_correlation_op(
        self, kind: str, op_id: str, step_idx: int, snap: dict[str, Any] | None
    ) -> None:
        if self.correlation is not None:
            if kind == "op_start":
                self.correlation.op_start(op_id, step_index=step_idx, action="op", argv=None, snapshot=snap)
            else:
                self.correlation.op_end(op_id, step_index=step_idx, action="op", rc=0, response=None, snapshot=snap)
        evidence_dir = self._evidence_dir_path()
        evidence_dir.mkdir(parents=True, exist_ok=True)
        corr_path = evidence_dir / "correlation.ndjson"
        # seq 由既有列數決定，與寫入放在同一個臨界區：parallel 子步驟同時進來時不得重號或漏列。
        with evidence_log.LOCK:
            seq = len(self._corr_records) + 1
            rec = {
                "schema_version": "correlation.v1",
                "run_id": self.run_id,
                "case_id": self.tc.name,
                "seq": seq,
                "mono_ts_ns": time.monotonic_ns(),
                "wall_ts": datetime.now(timezone.utc).isoformat(),
                "clock_id": getattr(self, "clock_id", "local-monotonic"),
                "op_id": op_id,
                "step_index": step_idx,
                "kind": kind,
                "action": "op",
                "argv": None,
                "rc": None,
                "response_sha256": None,
                "cmd_id": None,
                "wal_seq": snap.get("wal_seq", 0) if isinstance(snap, dict) else 0,
                "settled": snap.get("settled", True) if isinstance(snap, dict) else True,
                "wire": snap.get("wire") if isinstance(snap, dict) else None,
                "peer_open": snap.get("peer_open") if isinstance(snap, dict) else None,
                "marker": None,
                "marker_dir": None,
            }
            self._corr_records.append(rec)
            if self.correlation is None:
                evidence_log.append_line(
                    corr_path, json.dumps(rec, ensure_ascii=False, sort_keys=True, separators=(",", ":")),
                )

    def _release_held_endpoint(self, key: str) -> None:
        info = self._held_endpoints.pop(key, None)
        if not info:
            return
        info["stop"].set()
        fd = info.get("fd", -1)
        mode = info.get("mode")
        if fd >= 0:
            if mode == "excl":
                try:
                    import fcntl
                    import termios
                    fcntl.ioctl(fd, termios.TIOCNXCL)
                except Exception:
                    pass
            try:
                import fcntl
                fcntl.flock(fd, fcntl.LOCK_UN)
            except Exception:
                pass
            try:
                os.close(fd)
            except Exception:
                pass
        ser = info.get("ser")
        if ser is not None:
            try:
                ser.close()
            except Exception:
                pass


    def _settle_marker(self, op_id: str, step_idx: int) -> None:
        if self.correlation is None:
            return
        snapshot = self._bridge_snapshot(settle=True)
        if not isinstance(snapshot, dict) or snapshot.get("settled") is not True:
            self._settle_failure = f"bridge settle 未完成：{op_id}"
        self.correlation.op_start(op_id, step_index=step_idx, action="settle", argv=None, snapshot=snapshot)
        self.correlation.op_end(
            op_id,
            step_index=step_idx,
            action="settle",
            rc=0 if self._settle_failure is None else 1,
            response=None if self._settle_failure is None else {"error": "HARNESS_WINDOW_UNSETTLED"},
            snapshot=snapshot,
        )

    def _compare_evidence(self, compare_mode: str) -> dict[str, Any]:
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge.compare import CompareInputs, compare

        until_op = (
            compare_mode.partition(":")[2]
            if compare_mode.startswith("until_op:")
            else "__settle_end__" if compare_mode == "full"
            else None
        )
        port_map = {"uart0": (self.tc.target.get("com") or "COM0",)}
        rules = list(self.tc.bridge.get("rules") or [])
        if self._secrets and "secret_tx_unlogged" not in rules:
            rules.append("secret_tx_unlogged")
        result = compare(CompareInputs(
            evidence_dir=self.run_dir,
            wal_dir=self.run_dir / "wal",
            port_map=port_map,
            rules=tuple(rules),
            secrets=tuple(self._secrets),
            until_op=until_op,
        ))
        (self.run_dir / "comparison.json").write_text(
            json.dumps(result, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
            encoding="utf-8",
        )
        return result

    def _artifact_record(self, artifacts: dict[str, Any]) -> dict[str, Any]:
        from realhw.deployed_content import bracket

        return {
            **artifacts,
            "deployed_content": bracket(
                self._deployed_start,
                self._deployed_end,
                live=self._live_daemon,
            ),
        }

    @staticmethod
    def _git_value(*args: str) -> str | None:
        try:
            proc = subprocess.run(
                ["git", *args],
                cwd=ROOT_DIR,
                capture_output=True,
                text=True,
                timeout=5.0,
                check=False,
            )
            value = proc.stdout.strip()
            return value if proc.returncode == 0 and value else None
        except (OSError, subprocess.TimeoutExpired):
            return None

    @staticmethod
    def _sha256(path: pathlib.Path) -> str:
        if not path.is_file():
            return hashlib.sha256(b"").hexdigest()
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def _write_manifest(
        self,
        artifacts: dict[str, Any] | None,
        comparison: dict[str, Any] | None,
    ) -> None:
        self.run_dir.mkdir(parents=True, exist_ok=True)
        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from lib.artifact_identity import collect_artifacts
        from realhw import deployed_content
        from uart_stdio_bridge.evidence.manifest import platform_info

        cli_exe = resolve_cli_exe()
        cli_argv = resolve_cli_command()
        daemon_argv = resolve_daemon_argv()
        if not self._deployed_start:
            self._deployed_start = deployed_content.measure(cli_exe[0], daemon_argv=daemon_argv)
        if not self._deployed_end:
            self._deployed_end = deployed_content.measure(cli_exe[0], daemon_argv=daemon_argv)
        artifact_record = self._artifact_record(artifacts or collect_artifacts(cli_argv, daemon_argv, ROOT_DIR))

        bridge_src = ROOT_DIR / "tools" / "uart_stdio_bridge" / "src"
        if str(bridge_src) not in sys.path:
            sys.path.insert(0, str(bridge_src))
        from uart_stdio_bridge import TOOL_NAME, __version__
        from uart_stdio_bridge.identity import tool_tree_sha256

        tool_record = self._bridge_tool or {
            "name": TOOL_NAME,
            "version": __version__,
            "tree_sha256": tool_tree_sha256(),
            "approved": False,
        }
        case_path = pathlib.Path(self.tc.source_path) if self.tc.source_path else None
        case_path = case_path.resolve() if case_path and case_path.is_file() else None
        case_rel = case_path.relative_to(ROOT_DIR).as_posix() if case_path and case_path.is_relative_to(ROOT_DIR) else None
        case_revision = self._git_value("rev-parse", f"HEAD:{case_rel}") if case_rel else None
        case_sha = self._sha256(case_path) if case_path else hashlib.sha256(
            json.dumps({"name": self.tc.name, "steps": self.tc.steps}, sort_keys=True, default=str).encode("utf-8")
        ).hexdigest()
        if self._cases_yaml_digest is None:
            self._cases_yaml_digest, self._cases_frozen = self._acceptance_cases_info()
        cases_yaml_sha = self._cases_yaml_digest
        git_status = self._git_value("status", "--porcelain", "--untracked-files=all") or ""
        contract_status = self._git_value("status", "--porcelain", "--", "contracts") or ""
        evidence_map: dict[str, str] = {
            "wire": "wire.ndjson",
            "control": "control.ndjson",
            "correlation": "correlation.ndjson",
            "dut_stderr": "dut.stderr.log",
            "cli_log": "cli.ndjson",
        }
        evidence: dict[str, Any] = {}
        for key, filename in evidence_map.items():
            path = self.run_dir / filename
            evidence[key] = (
                {"path": path.relative_to(self.run_dir).as_posix(), "sha256": self._sha256(path)}
                if path.is_file()
                else None
            )
        wal_dir = self.run_dir / "wal"
        bridge_manifest_path = self.run_dir / "bridge-manifest.json"
        bridge_manifest_sha = self._sha256(bridge_manifest_path) if bridge_manifest_path.is_file() else None
        bridge_dut: dict[str, Any] = {}
        if bridge_manifest_path.is_file():
            try:
                bridge_manifest = json.loads(bridge_manifest_path.read_text(encoding="utf-8"))
                value = bridge_manifest.get("dut") if isinstance(bridge_manifest, dict) else None
                if isinstance(value, dict):
                    bridge_dut = value
            except (OSError, ValueError, TypeError):
                bridge_dut = {}

        target_json = TargetConfig.from_yaml(self.tc.target).to_json()
        target_sha = hashlib.sha256(
            json.dumps(target_json, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        ).hexdigest()
        scenario_sha = None
        if self.tc.scenario is not None:
            scenario_sha = hashlib.sha256(
                json.dumps(self.tc.scenario, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
            ).hexdigest()
        topology = (
            "faketarget_pty" if self.mode == "pty" else
            "dut_in_container_daemon_native" if self.dut_mode == "docker" else
            "dut_local_process_daemon_native"
        )
        transport = "faketarget_pty" if self.mode == "pty" else self.transport_mode
        daemon_side = self._daemon_device_path if self.mode == "bridge" else None
        bridge_side = self.bridge_com if self.mode == "bridge" and os.name == "nt" else daemon_side
        platform_record = platform_info(endpoint="win-serial" if self.mode == "bridge" and os.name == "nt" else "posix-pty" if self.mode == "bridge" else None)
        if self.mode == "pty":
            platform_record.setdefault("evidence_insufficient", []).append("bridge evidence not applicable in pty mode")
        manifest = {
            "schema_version": "l15-manifest.v1",
            "run_id": self.run_id,
            "case_id": self.tc.name,
            "created_at": datetime.now(timezone.utc).isoformat(),
            "mode": self.mode,
            "topology": topology,
            "transport": {
                "mode": transport,
                "port_id": "uart0",
                "daemon_side": daemon_side,
                "bridge_side": bridge_side,
            },
            "artifacts": artifact_record,
            "tool": tool_record,
            "dut": {
                "mode": "faketarget" if self.mode == "pty" else self.dut_mode,
                "image": self.dut_image or (self.tc.scenario or {}).get("image"),
                "image_id": bridge_dut.get("image_id"),
                "target_sha256": target_sha,
                "scenario_sha256": scenario_sha,
                "seed": (self.tc.scenario or {}).get("seed", 0),
            },
            "repo_git_revision": self._git_value("rev-parse", "HEAD"),
            "repo_dirty": bool(git_status),
            "contract_revision": self._git_value("rev-parse", "HEAD:contracts"),
            "contract_dirty": bool(contract_status),
            "cases_yaml_sha256": cases_yaml_sha,
            "case": {
                "source_path": str(case_path) if case_path else "inline-case",
                "sha256": case_sha,
                "revision": case_revision,
            },
            "platform": platform_record,
            "bridge_manifest_sha256": bridge_manifest_sha,
            "evidence": {
                **evidence,
                "wal_dir": "wal" if wal_dir.is_dir() else None,
            },
        }
        if self.stage3_context is not None:
            manifest["stage3_context"] = self.stage3_context
        (self.run_dir / "manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
            encoding="utf-8",
        )
        if comparison is not None and not (self.run_dir / "comparison.json").is_file():
            (self.run_dir / "comparison.json").write_text(
                json.dumps(comparison, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                encoding="utf-8",
            )

    def _log(self, msg: str) -> None:
        if self.verbose:
            print(f"    {msg}")

    # -- 步驟分派 --

    def _exec_step(self, step: dict[str, Any], step_idx: int, *, parent_op_id: Any = _INHERIT_PARENT) -> None:
        """執行一個步驟。

        `parent_op_id`：parallel 子步驟由 `_step_parallel` 直接傳入該 parallel 步驟的 op_id；其他呼叫沿用
        目前執行緒 op 脈絡的 parent_op_id（頂層為 None）。handler 執行期間以執行緒區域設定本步驟的 op 脈絡。
        """
        action = step.get("action", "")
        if parent_op_id is _INHERIT_PARENT:
            parent_op_id = self._op_context().get("parent_op_id")
        self._log(f"步驟 {step_idx}: {action}")

        applicable = step.get("platforms")
        if applicable is not None:
            if not isinstance(applicable, list):
                raise StepError(f"步驟 {step_idx}: platforms 必須為清單")
            names = [str(x) for x in applicable]
            if host_platform() not in names:
                self._not_applicable_steps.append({
                    "step": step_idx, "action": str(action), "platforms": names, "host": host_platform(),
                })
                self._log(f"步驟 {step_idx}: {action} 不適用於 {host_platform()}（not_applicable，不計 PASS）")
                return

        if action in BRIDGE_ONLY_ACTIONS:
            is_bridge = (self.mode == "bridge") or (self.harness is not None and getattr(self.harness, "bridge", None) is not None)
            if not is_bridge:
                raise StepError(f"步驟 {step_idx}: bridge-only action '{action}' 在非 bridge 模式下不可用")

        handler = {
            "wait_ready": self._step_wait_ready,
            "cli": self._step_cli,
            "wait_command_done": self._step_wait_command_done,
            "parallel": self._step_parallel,
            "attach_console": self._step_attach_console,
            "console_write": self._step_console_write,
            "console_read": self._step_console_read,
            "detach_console": self._step_detach_console,
            "assert_state": self._step_assert_state,
            "assert_wal": self._step_assert_wal,
            "sleep": self._step_sleep,
            "inject_device_event": self._step_inject_device_event,
            "target_stop_responding": self._step_target_stop,
            "repeat": self._step_repeat,
            "shell": self._step_shell,
            "target_emit": self._step_target_emit,
            "wait_for_file": self._step_wait_for_file,
            "write_file": self._step_write_file,
            "wait_state": self._step_wait_state,
            "op_begin": self._step_op_begin,
            "op_end": self._step_op_end,
            "bridge_control": self._step_bridge_control,
            "dut_control": self._step_dut_control,
            "wait_wire_marker": self._step_wait_wire_marker,
            "assert_zero_tx": self._step_assert_zero_tx,
            "assert_wire_contiguous": self._step_assert_wire_contiguous,
            "assert_compare": self._step_assert_compare,
            "wal_control": self._step_wal_control,
            "assert_wal_meta": self._step_assert_wal_meta,
            "assert_wal_marker": self._step_assert_wal_marker,
            "assert_command_resolved": self._step_assert_command_resolved,
            "assert_wire_absent": self._step_assert_wire_absent,
            "assert_peer_closed": self._step_assert_peer_closed,
            "hold_endpoint": self._step_hold_endpoint,
            "release_endpoint": self._step_release_endpoint,
            "external_open": self._step_external_open,
            "external_close": self._step_external_close,
            "measure_rpc_latency": self._step_measure_rpc_latency,
            "measure_event_latency": self._step_measure_event_latency,
            "wait_cli_until": self._step_wait_cli_until,
            "assert_when": self._step_assert_when,
            "assert_value": self._step_assert_value,
            "assert_wire_offsets": self._step_assert_wire_offsets,
            "assert_any": self._step_assert_any,
            "assert_wal_tx_total": self._step_assert_wal_tx_total,
            "assert_wire_tx_window": self._step_assert_wire_tx_window,
            "assert_wal_window": self._step_assert_wal_window,
            "query_dut_generation": self._step_query_dut_generation,
        }.get(action)

        if handler is None:
            raise StepError(f"步驟 {step_idx}: 未知 action '{action}'")
        op_id = f"s{step_idx:03d}-{action}"
        snapshot = None
        settle_start = self.mode == "bridge" and self.tc.bridge.get("compare", "none") == f"until_op:{op_id}"
        is_op_boundary = action in ("op_begin", "op_end")
        if self.correlation is not None and not is_op_boundary:
            snapshot = self._bridge_snapshot(settle=settle_start)
            argv = self._expand(step.get("argv", [])) if action == "cli" else None
            self.correlation.op_start(
                op_id,
                step_index=step_idx,
                action=str(action),
                argv=list(argv) if isinstance(argv, list) else None,
                snapshot=snapshot,
            )
        try:
            with self._op_scope(op_id=op_id, parent_op_id=parent_op_id, step_index=step_idx, action=str(action)):
                response = handler(step, step_idx)
            if str(action).startswith("assert_"):
                self._assert_steps_passed += 1
        except Exception as exc:
            if self.correlation is not None and not is_op_boundary:
                self.correlation.op_end(
                    op_id,
                    step_index=step_idx,
                    action=str(action),
                    rc=1,
                    response={"error": f"{type(exc).__name__}: {exc}"},
                    snapshot=self._bridge_snapshot(settle=False),
                )
            raise
        if self.correlation is not None and not is_op_boundary:
            end_snapshot = self._bridge_snapshot(settle=False)
            response_obj = response if isinstance(response, dict) else None
            self.correlation.op_end(
                op_id,
                step_index=step_idx,
                action=str(action),
                rc=response_obj.get("_rc", 0) if response_obj else 0,
                response=response_obj,
                snapshot=end_snapshot,
            )
        if action == "wait_ready" and not getattr(self, "_has_settle_start", False):
            self._has_settle_start = True
            self._settle_marker("__settle_start__", step_idx)

    # -- 變數展開 --

    def _require_resolved(self, value: Any, idx: int, what: str) -> None:
        """展開後仍殘留 {var.field} 樣板即 fail-closed。

        原本未解析的樣板會被字面字串送進 CLI／wait，導致錯誤的 cmd_id 或 argv 被當成真實失敗，掩蓋變數未就緒的真因。
        此處改為 StepError，並附上對應 save_as 變數的實際 CLI 回應，方便判讀。
        DUT 端 shell 參數展開（如 ``${HOME}``）不視為樣板，見 ``_UNRESOLVED_TEMPLATE_RE``。
        """
        leftovers: list[str] = []
        declared = _declared_save_as_names(getattr(self, "tc", None))

        def _scan(item: Any) -> None:
            if isinstance(item, str):
                leftovers.extend(m.group(0) for m in _UNRESOLVED_TEMPLATE_RE.finditer(item))
                leftovers.extend(m.group(0) for m in _SHELL_BRACE_NAME_RE.finditer(item) if m.group(1) in declared)
            elif isinstance(item, list):
                for entry in item:
                    _scan(entry)
            elif isinstance(item, dict):
                for entry in item.values():
                    _scan(entry)

        _scan(value)
        if not leftovers:
            return
        roots = sorted({token.lstrip("$").strip("{}").split(".")[0] for token in leftovers})
        context = {root: self.variables.get(root) for root in roots}
        raise StepError(
            f"步驟 {idx}: {what} 含未解析的樣板 {leftovers}；對應變數的實際 CLI 回應：{context}"
        )

    def _expand(self, value: Any) -> Any:
        """展開 {var.field} 參照，支援 _plus_one_x 與 {N_x} 衍生變數。

        另支援一層巢狀參照 `{prefix{inner}suffix}`（例如 `{w_{repeat.index}.cmd_id}`）：先展開內層名稱，
        再以結果組成外層名稱展開；內層未解析時整段維持原字面（交由 `_require_resolved` 擋下）。
        """
        if isinstance(value, str):
            def _replace(m: re.Match[str]) -> str:
                path = m.group(1)
                num_x = re.match(r"^(\d+)_x$", path)
                if num_x:
                    return "x" * int(num_x.group(1))
                parts = path.split(".")
                current: Any = self.variables
                for p in parts:
                    if isinstance(current, dict):
                        if p in current:
                            current = current[p]
                        elif p.endswith("_plus_one_x") and p[:-11] in current:
                            val = current[p[:-11]]
                            if isinstance(val, int) and not isinstance(val, bool):
                                current = "x" * (val + 1)
                            else:
                                return m.group(0)
                        else:
                            return m.group(0)
                    else:
                        return m.group(0)
                return str(current) if current is not None else m.group(0)
            def _replace_nested(m: re.Match[str]) -> str:
                inner = _replace(re.match(r"\{([a-zA-Z0-9_.]+)\}", m.group(2)))  # type: ignore[arg-type]
                if inner == m.group(2) or not re.fullmatch(r"[a-zA-Z0-9_.]*", inner):
                    return m.group(0)
                return "{" + m.group(1) + inner + m.group(3) + "}"
            value = re.sub(r"(?<!\$)\{([a-zA-Z0-9_.]*)(\{[a-zA-Z0-9_.]+\})([a-zA-Z0-9_.]*)\}", _replace_nested, value)
            return re.sub(r"(?<!\$)\{([a-zA-Z0-9_.]+)\}", _replace, value)
        if isinstance(value, list):
            return [self._expand(v) for v in value]
        if isinstance(value, dict):
            return {k: self._expand(v) for k, v in value.items()}
        return value

    def _step_op_begin(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        op_id = str(self._expand(step.get("op_id", f"op-{idx}")))
        if op_id in self._ops and "start" in self._ops[op_id]:
            raise StepError(f"步驟 {idx}: 重複的 op_id '{op_id}'")
        if re.match(r"^s\d{3}-", op_id) or op_id in ("__settle_start__", "__settle_end__"):
            raise StepError(f"步驟 {idx}: op_id '{op_id}' 不得使用保留名稱或前綴 'sNNN-'")
        settle = bool(step.get("settle", True))
        snap = self._bridge_snapshot(settle=settle)
        self._ops.setdefault(op_id, {})["start"] = snap
        # OD-39 gaps #9：窗口以 CLOCK_MONOTONIC 記錄，供 assert_wal_window 對 WAL mono_ts_ns（同機同時鐘）
        self._ops[op_id]["start_mono_ns"] = time.monotonic_ns()
        self._record_correlation_op("op_start", op_id, idx, snap)
        return {"op_id": op_id, "snapshot": snap}

    def _step_op_end(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        op_id = str(self._expand(step.get("op_id", f"op-{idx}")))
        if op_id not in self._ops or "start" not in self._ops[op_id]:
            raise StepError(f"步驟 {idx}: op_end 找不到未結案的 op_begin '{op_id}'")
        settle = bool(step.get("settle", True))
        snap = self._bridge_snapshot(settle=settle)
        self._ops[op_id]["end"] = snap
        self._ops[op_id]["end_mono_ns"] = time.monotonic_ns()
        self._record_correlation_op("op_end", op_id, idx, snap)
        return {"op_id": op_id, "snapshot": snap}

    def _step_bridge_control(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        action_name = str(self._expand(step.get("action_name") or step.get("action", "")))
        params = self._expand(step.get("params") or {})
        expect_error = step.get("expect_error")
        if self.harness is None or getattr(self.harness, "bridge", None) is None:
            raise StepError(f"步驟 {idx}: harness 或 bridge 尚未建立")
        try:
            return self.harness.bridge.call(action_name, params=params)
        except Exception as exc:
            if expect_error and expect_error in str(exc):
                return {"ok": False, "error": str(exc)}
            raise StepError(f"bridge_control '{action_name}' 失敗: {exc}") from exc

    def _step_dut_control(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        msg = self._expand(step.get("msg"))
        if msg is None:
            action_name = self._expand(step.get("action_name"))
            params = self._expand(step.get("params") or {})
            if action_name:
                msg = {"action": action_name, **params}
            else:
                msg = {k: self._expand(v) for k, v in step.items() if k not in ("action", "expect_error")}
        expect_error = step.get("expect_error")
        if self.harness is None or getattr(self.harness, "bridge", None) is None:
            raise StepError(f"步驟 {idx}: harness 或 bridge 尚未建立")
        try:
            return self.harness.bridge.call("dut_control", params={"msg": msg} if isinstance(msg, dict) else msg)
        except Exception as exc:
            if expect_error and expect_error in str(exc):
                return {"ok": False, "error": str(exc)}
            raise StepError(f"dut_control 失敗: {exc}") from exc

    def _step_wait_wire_marker(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        marker_str = str(self._expand(step.get("marker", "")))
        marker_bytes = marker_str.encode("latin-1")
        obs = str(self._expand(step.get("observation", "serial_read")))
        timeout_s = float(self._expand(step.get("timeout_s", 15.0)))
        evidence_dir = self._evidence_dir_path()
        tail = WireTail(evidence_dir / "wire.ndjson")
        pos = tail.find(marker_bytes, observation=obs, timeout_s=timeout_s)
        if pos is None:
            raise StepError(f"步驟 {idx}: wait_wire_marker 逾時 ({timeout_s}s)，找不到 marker: {marker_str!r} in {obs}")
        return {"position": pos}

    def _step_assert_zero_tx(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        op_id = str(self._expand(step.get("op_id", "")))
        cp = self._checkpoint()
        inputs = self._build_compare_inputs(checkpoint=cp)
        from uart_stdio_bridge.compare import comparator
        res = comparator.check_zero_tx(inputs, op_id=op_id)
        verdict = res.get("verdict")
        if verdict == "INSUFFICIENT_EVIDENCE":
            raise StepError(f"INSUFFICIENT_EVIDENCE: assert_zero_tx({op_id}) 證據不足: {res.get('detail')}")
        if verdict != "PASS":
            raise StepError(f"assert_zero_tx({op_id}) 失敗: {res.get('detail')}")
        return res

    def _step_assert_wire_contiguous(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        raw_payloads = step.get("payloads", [])
        expanded = self._expand(raw_payloads)
        payloads = [p.encode("latin-1") if isinstance(p, str) else bytes(p) for p in expanded]
        cp = self._checkpoint()
        inputs = self._build_compare_inputs(checkpoint=cp)
        from uart_stdio_bridge.compare import comparator
        res = comparator.check_contiguous(inputs, payloads)
        verdict = res.get("verdict")
        if verdict != "PASS":
            raise StepError(f"assert_wire_contiguous 失敗 ({verdict}): {res.get('detail')}")
        return res

    def _step_assert_compare(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        until_op = self._expand(step.get("until_op"))
        cp = self._checkpoint()
        inputs = self._build_compare_inputs(until_op=until_op, checkpoint=cp)
        from uart_stdio_bridge.compare import comparator
        res = comparator.compare(inputs)
        verdict = res.get("verdict")
        if verdict != "PASS":
            raise StepError(f"assert_compare 失敗 ({verdict}): {res.get('problems') or res.get('reasons')}")
        return res

    def _step_wal_control(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        op = str(self._expand(step.get("op", "")))
        wal_dir = self._wal_dir_path()
        if op == "unlink_current":
            raw_wal = wal_dir / "raw.wal.ndjson"
            if raw_wal.exists():
                os.unlink(raw_wal)
            return {"ok": True}
        elif op == "hold_reader":
            seconds = float(self._expand(step.get("seconds", 5.0)))
            raw_wal = wal_dir / "raw.wal.ndjson"
            def _hold():
                try:
                    with open(raw_wal, "rb") as f:
                        time.sleep(seconds)
                except Exception:
                    pass
            # 讀取 handle 於 sleep 結束後才釋放；登記於 harness，stop() 等待其結束後才回收臨時目錄（WinError 32）。
            holder = threading.Thread(target=_hold, name=f"wal-hold-reader-step{idx}", daemon=True)
            holder.start()
            if self.harness is not None:
                self.harness.register_handle_holder(holder)
            return {"ok": True}
        elif op == "reset":
            return self._cli(["wal", "reset"])
        raise StepError(f"未知 wal_control op: '{op}'")

    def _step_assert_wal_meta(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        contains_value = self._expand(step.get("contains_value"))
        loss_flag = step.get("loss_flag")
        has_keys = self._expand(step.get("has_keys"))
        wal_dir = self._wal_dir_path()
        if not wal_dir.is_dir():
            raise StepError(f"assert_wal_meta: WAL 目錄不存在: {wal_dir}")
        for wal_path in sorted(wal_dir.glob("raw.wal.ndjson*")):
                for line in wal_path.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    try:
                        rec = json.loads(line)
                    except Exception:
                        continue
                    if rec.get("dir") != "META":
                        continue
                    meta = rec.get("meta") or {}
                    if loss_flag is not None and rec.get("loss_flag") != loss_flag:
                        continue
                    if contains_value is not None:
                        val_match = any(contains_value == v or contains_value == str(v) for v in meta.values())
                        if not val_match:
                            continue
                    if has_keys is not None:
                        if not all(k in meta for k in has_keys):
                            continue
                    return {"ok": True, "record": rec}
        raise StepError(f"assert_wal_meta 失敗: WAL 中未找到符合條件的 META 紀錄: {step}")

    def _step_assert_wal_marker(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        marker_str = str(self._expand(step.get("marker", "")))
        marker_bytes = marker_str.encode("latin-1")
        expected_dir = str(self._expand(step.get("dir", "TX")))
        wal_dir = self._wal_dir_path()
        if wal_dir.is_dir():
            for wal_path in sorted(wal_dir.glob("raw.wal.ndjson*")):
                for line in wal_path.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    try:
                        rec = json.loads(line)
                    except Exception:
                        continue
                    if rec.get("dir") != expected_dir:
                        continue
                    b64 = rec.get("payload_b64")
                    if not b64:
                        continue
                    try:
                        payload = base64.b64decode(b64, validate=True)
                    except Exception:
                        continue
                    import zlib
                    actual_crc = f"{zlib.crc32(payload):08x}"
                    expected_crc = str(rec.get("crc32", "")).lower()
                    if actual_crc != expected_crc:
                        raise StepError(f"assert_wal_marker: CRC32 不符 ({actual_crc} != {expected_crc})")
                    if len(payload) != rec.get("len"):
                        raise StepError(f"assert_wal_marker: len 不符 ({len(payload)} != {rec.get('len')})")
                    if marker_bytes in payload:
                        return {"ok": True, "record": rec}
        raise StepError(f"assert_wal_marker 失敗: WAL {expected_dir} 中未找到包含 marker {marker_str!r} 之紀錄")

    def _step_assert_command_resolved(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        from_key = str(self._expand(step.get("from", "")))
        saved = self.variables.get(from_key)
        if saved is None:
            raise StepError(f"assert_command_resolved: 找不到變數 '{from_key}'")
        timeout_s = float(self._expand(step.get("timeout_s", 15.0)))
        payload_str = str(self._expand(step.get("payload", "")))
        payload_bytes = payload_str.encode("latin-1")
        cmd_id = saved.get("cmd_id")
        if cmd_id:
            deadline = time.monotonic() + timeout_s
            last_status = None
            # cmd_id 來自 save_as 變數，模板記成 `{<from>.cmd_id}`，不寫執行期的值（BR-N1）
            status_template = ["cmd", "status", "--cmd-id", "{" + str(step.get("from", "")) + ".cmd_id}"]

            def _resolved(res: dict[str, Any]) -> bool:
                # 依這筆回應離開迴圈：查詢失敗／缺 command.status、終態、未知狀態；只有 accepted／running 繼續輪詢
                cmd_info = res.get("command") or {}
                if not res.get("ok") or "status" not in cmd_info:
                    return True
                return cmd_info.get("status") not in ("accepted", "running")

            attempt = 0
            while True:
                res, final = self._cli(
                    ["cmd", "status", "--cmd-id", cmd_id],
                    argv_template=status_template,
                    poll=PollSpec("assert_command_resolved", attempt, _resolved),
                )
                attempt += 1
                cmd_info = res.get("command") or {}
                if final:
                    if not res.get("ok") or "status" not in cmd_info:
                        raise StepError(f"assert_command_resolved: cmd status 回應缺少 command.status: {res}")
                    status = cmd_info.get("status")
                    last_status = status
                    if status in TERMINAL_COMMAND_STATUSES:
                        break
                    raise StepError(f"assert_command_resolved: 未知 command 狀態: {status!r}")
                status = cmd_info.get("status") if isinstance(cmd_info, dict) else None
                last_status = status
                if time.monotonic() >= deadline:
                    raise StepError(f"assert_command_resolved: 命令 {cmd_id} 逾時 ({timeout_s}s) 未到達終態，最後狀態: {status}")
                time.sleep(0.05)
            count = self._count_wire_occurrences(payload_bytes, observation="serial_read")
            if count > 1:
                raise StepError(f"assert_command_resolved: 被接受命令 payload 出現 {count} 次 (超過 1 次)")
            return {"status": last_status, "count": count}
        else:
            error_code = saved.get("error_code")
            if not error_code:
                raise StepError(f"assert_command_resolved: 命令被拒但 error_code 為空: {saved}")
            count = self._count_wire_occurrences(payload_bytes, observation="serial_read")
            if count != 0:
                raise StepError(f"assert_command_resolved: 被拒命令 payload 出現 {count} 次 (預期 0 次)")
            return {"error_code": error_code, "count": 0}

    def _step_assert_wire_absent(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        marker_str = str(self._expand(step.get("marker", "")))
        marker_bytes = marker_str.encode("latin-1")
        after_op = str(self._expand(step.get("after_op", "")))
        obs = str(self._expand(step.get("observation", "serial_read")))
        cp = self._checkpoint()

        corr_records = self._load_correlation_records()
        op_end_rec = None
        for r in corr_records:
            if r.get("op_id") == after_op and r.get("kind") == "op_end":
                op_end_rec = r
        if op_end_rec is None:
            snap = self._ops.get(after_op, {}).get("end")
            if snap:
                op_end_rec = {"settled": snap.get("settled", True), "wire": snap.get("wire", {})}
        if op_end_rec is None:
            raise StepError(f"assert_wire_absent: 找不到 after_op '{after_op}' 的 op_end 紀錄")
        if not op_end_rec.get("settled", True):
            raise StepError("INSUFFICIENT_EVIDENCE: after_op 快照未 settled")

        wire_info = op_end_rec.get("wire") or {}
        start_offset = (wire_info.get("offsets") or {}).get(obs, 0)

        wire_records = self._load_wire_records(checkpoint=cp)
        stream = bytearray()
        for r in wire_records:
            if r.get("observation") == obs and r.get("payload_b64"):
                offset = int(r.get("stream_offset", 0))
                try:
                    data = base64.b64decode(r["payload_b64"], validate=True)
                except Exception:
                    continue
                end_offset = offset + len(data)
                if end_offset > start_offset:
                    slice_start = max(0, start_offset - offset)
                    stream.extend(data[slice_start:])
        if marker_bytes in bytes(stream):
            raise StepError(f"assert_wire_absent: wire observation '{obs}' 在 '{after_op}' 之後出現 marker: {marker_str!r}")
        return {"ok": True}

    def _step_assert_peer_closed(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        at_op = str(self._expand(step.get("at_op", "")))
        until_op = str(self._expand(step.get("until_op", "")))

        at_snap = self._ops.get(at_op, {}).get("end")
        if at_snap is None:
            corr_records = self._load_correlation_records()
            for r in corr_records:
                if r.get("op_id") == at_op and r.get("kind") == "op_end":
                    at_snap = r.get("snapshot") or r
                    break
        if at_snap is None:
            raise StepError(f"assert_peer_closed: 找不到 '{at_op}' 的 op_end 快照")

        peer_open = at_snap.get("peer_open")
        if peer_open is None:
            raise StepError("cap_missing:peer_state: 端點未提供 peer_state 觀測（例如 peer_gate 未啟用的 COM 端點）")
        if peer_open is True:
            raise StepError(f"assert_peer_closed: '{at_op}' op_end 快照 peer_open 為 True（端點未及時關閉）")

        at_seq = 0
        if isinstance(at_snap, dict):
            wire_dict = at_snap.get("wire") or {}
            at_seq = int(wire_dict.get("wire_seq", 0))

        until_snap = self._ops.get(until_op, {}).get("start")
        if until_snap is None:
            corr_records = self._load_correlation_records()
            for r in corr_records:
                if r.get("op_id") == until_op and r.get("kind") == "op_start":
                    until_snap = r.get("snapshot") or r
                    break
        if until_snap is None:
            raise StepError(f"assert_peer_closed: 找不到 '{until_op}' 的 op_start 快照")

        until_seq = sys.maxsize
        if isinstance(until_snap, dict):
            wire_dict = until_snap.get("wire") or {}
            until_seq = int(wire_dict.get("wire_seq", sys.maxsize))

        wire_records = self._load_wire_records()
        for r in wire_records:
            seq = int(r.get("seq", 0))
            if seq > at_seq and seq <= until_seq:
                if r.get("dir") == "META":
                    meta = r.get("meta") or {}
                    if meta.get("event") == "peer_state" and meta.get("open") is True:
                        raise StepError(f"assert_peer_closed: 在 {at_op} 與 {until_op} 之間出現 peer_state open:true")
        return {"ok": True}

    def _step_hold_endpoint(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        mode = str(self._expand(step.get("mode", "open")))
        if mode not in ("open", "flock", "excl"):
            raise StepError(f"hold_endpoint: 不支援的 mode '{mode}'，必須為 open/flock/excl")
        seconds = float(self._expand(step.get("seconds", 10.0)))
        save_as = str(self._expand(step.get("save_as", "h")))

        desc = self._bridge_describe()
        opened = False
        error = None
        fd = -1
        ser = None

        if os.name == "nt":
            port = self.daemon_com or desc.get("daemon_com") or "COM20"
            try:
                import serial
                ser = serial.Serial(port, exclusive=True)
                opened = True
            except Exception as exc:
                opened = False
                error = str(exc)
        else:
            slave_path = desc.get("slave_path")
            if not slave_path and self.harness:
                candidate = self.harness.root / "by-id" / "fake-uart0"
                if candidate.exists() or candidate.is_symlink():
                    slave_path = str(candidate)
            if not slave_path:
                raise StepError("hold_endpoint: 無法取得 slave_path")
            try:
                fd = os.open(slave_path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
                import fcntl
                if mode in ("flock", "excl"):
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                if mode == "excl":
                    import termios
                    fcntl.ioctl(fd, termios.TIOCEXCL)
                opened = True
            except Exception as exc:
                opened = False
                error = str(exc)
                if fd >= 0:
                    try:
                        os.close(fd)
                    except Exception:
                        pass
                fd = -1

        holder_info = {
            "opened": opened,
            "error": error,
            "fd": fd,
            "ser": ser,
            "mode": mode,
            "stop": threading.Event(),
        }
        self._held_endpoints[save_as] = holder_info
        self.variables[save_as] = {"opened": opened, "error": error}

        expect = step.get("expect")
        if expect is not None:
            if "opened" in expect and expect["opened"] != opened:
                raise StepError(f"hold_endpoint: opened 預期為 {expect['opened']}，實際為 {opened} (error={error})")

        if opened and (fd >= 0 or ser is not None):
            def _bg_hold():
                holder_info["stop"].wait(timeout=seconds)
                self._release_held_endpoint(save_as)
            threading.Thread(target=_bg_hold, daemon=True).start()

        return {"opened": opened, "error": error}

    def _step_release_endpoint(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        from_key = str(self._expand(step.get("from", "")))
        self._release_held_endpoint(from_key)
        return {"ok": True}

    # -- P5 Task 21a：Slice 2.1 動作（外部持有、延遲量測、條件等待；控制只經協調器，§15.3） --

    def _append_external_control(self, record: dict[str, Any]) -> None:
        """外部持有動作的協調器紀錄。

        `control.ndjson` 由 bridge 獨占寫入（control.v1、seq 連號且 checkpoint 以前綴 SHA-256 防竄改），
        協調器不得插寫；故寫入同目錄的 `control.external.ndjson`（同樣逐行 NDJSON、含子行程 pid），
        並由 correlation.ndjson 的 op_end response 交叉記錄。
        """
        path = self._evidence_dir_path() / "control.external.ndjson"
        path.parent.mkdir(parents=True, exist_ok=True)
        rec = {
            "schema_version": "control.external.v1",
            "run_id": self.run_id,
            "case_id": self.tc.name,
            "mono_ts_ns": time.monotonic_ns(),
            "wall_ts": datetime.now(timezone.utc).isoformat(),
            **record,
        }
        evidence_log.append_line(path, json.dumps(rec, ensure_ascii=False, sort_keys=True, separators=(",", ":")))

    def _external_target_path(self, step: dict[str, Any], idx: int) -> str:
        explicit = step.get("path")
        if explicit:
            return str(self._expand(explicit))
        target = str(self._expand(step.get("target", "")))
        if target not in scenario_actions.EXTERNAL_TARGETS:
            raise StepError(
                f"步驟 {idx}: external_open 的 target '{target}' 不支援，必須為 {sorted(scenario_actions.EXTERNAL_TARGETS)}"
            )
        if target == "session_slave":
            slave = self._bridge_describe().get("slave_path")
            if not slave:
                raise StepError(f"步驟 {idx}: external_open target=session_slave 無法取得 bridge slave_path")
            return str(slave)
        if self.harness is None:
            raise StepError(f"步驟 {idx}: external_open target=by_id_link 需要 harness")
        link = self.harness.root / "by-id" / "fake-uart0"
        if not (link.exists() or link.is_symlink()):
            raise StepError(f"步驟 {idx}: external_open target=by_id_link 找不到 {link}")
        return str(link)

    def _step_external_open(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        hold = str(self._expand(step.get("hold", "")))
        if hold not in scenario_actions.EXTERNAL_HOLD_MODES:
            raise StepError(
                f"步驟 {idx}: external_open 的 hold '{hold}' 不支援，必須為 {sorted(scenario_actions.EXTERNAL_HOLD_MODES)}"
            )
        save_as = str(self._expand(step.get("save_as", "ext")))
        if save_as in self._external_holders:
            raise StepError(f"步驟 {idx}: external_open save_as '{save_as}' 仍在持有中，須先 external_close")
        path = self._external_target_path(step, idx)
        holder = scenario_actions.ExternalHolder(path, hold)
        try:
            result = holder.start(timeout_s=float(step.get("timeout_s", 5.0)))
        except RuntimeError as exc:
            raise StepError(f"步驟 {idx}: external_open 失敗：{exc}") from exc
        if result["opened"]:
            self._external_holders[save_as] = holder
        self.variables[save_as] = {"opened": result["opened"], "errno": result["errno"], "pid": result["pid"]}
        self._append_external_control({
            "action": "external_open",
            "step_index": idx,
            "save_as": save_as,
            "target": step.get("target"),
            "path": path,
            "hold": hold,
            "result": dict(result),
        })
        # R0-F3：release 後的外部開啟得 EBUSY 表示 daemon 關閉前未解除獨占 → 情境 FAIL（不得轉 DEVICE_STILL_HELD 或 SKIP）
        if not result["opened"] and result["errno"] == 16 and step.get("allow_ebusy") is not True:
            raise StepError(
                f"步驟 {idx}: external_open 得 EBUSY（errno 16）：端點仍被獨占，daemon 關閉前未解除 TIOCEXCL（R0-F3）"
            )
        expect = step.get("expect")
        if isinstance(expect, dict):
            for key in ("opened", "errno"):
                if key in expect and self._expand(expect[key]) != result[key]:
                    raise StepError(f"步驟 {idx}: external_open {key} 預期 {expect[key]!r}，實際 {result[key]!r}（{result}）")
        return {"opened": result["opened"], "errno": result["errno"], "pid": result["pid"]}

    def _close_external_holder(self, key: str, *, step_idx: int, strict: bool) -> dict[str, Any]:
        holder = self._external_holders.pop(key, None)
        if holder is None:
            if strict:
                raise StepError(f"步驟 {step_idx}: external_close 找不到持有中的 '{key}'")
            return {"closed": True, "note": "not_held"}
        try:
            result = holder.close(timeout_s=5.0)
        except RuntimeError as exc:
            self._append_external_control({
                "action": "external_close", "step_index": step_idx, "from": key, "pid": holder.pid,
                "result": None, "error": str(exc),
            })
            if strict:
                raise StepError(f"步驟 {step_idx}: external_close 失敗：{exc}") from exc
            return {"closed": False, "error": str(exc)}
        self._append_external_control({
            "action": "external_close", "step_index": step_idx, "from": key, "pid": holder.pid, "result": result,
        })
        if isinstance(self.variables.get(key), dict):
            self.variables[key] = {**self.variables[key], "closed": result.get("closed") is True}
        if strict and result.get("closed") is not True:
            raise StepError(f"步驟 {step_idx}: external_close 未確認 fd 已關或獨占已解除：{result}")
        if strict and holder.hold == "flock_tiocexcl" and result.get("tiocnxcl") is not True:
            raise StepError(f"步驟 {step_idx}: external_close 未成功 TIOCNXCL：{result}")
        return result

    def _step_external_close(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        from_key = str(self._expand(step.get("from", "")))
        if not from_key:
            raise StepError(f"步驟 {idx}: external_close 缺少 from")
        return self._close_external_holder(from_key, step_idx=idx, strict=True)

    def _measurement_slot(self) -> dict[str, Any]:
        if self.comparison is None:
            self.comparison = {}
        return self.comparison

    def _take_measurements(self) -> dict[str, Any]:
        """取出量測動作寫入的欄位；若 comparison 只有量測欄位（無 verdict），一併清空。"""
        keys = ("latency_samples_ms", "event_latency", "latency_method")
        if self.comparison is None:
            return {}
        taken = {k: self.comparison[k] for k in keys if k in self.comparison}
        if "verdict" not in self.comparison:
            self.comparison = None
        return taken

    def _store_measurements(self, measurements: dict[str, Any]) -> None:
        """量測欄位併入 comparison.json；compare=none 時另寫 latency.json（不憑空產生 verdict）。"""
        if not measurements:
            return
        self.run_dir.mkdir(parents=True, exist_ok=True)
        if self.comparison is not None:
            for key, value in measurements.items():
                if isinstance(value, dict) and isinstance(self.comparison.get(key), dict):
                    self.comparison[key].update(value)
                else:
                    self.comparison[key] = value
            (self.run_dir / "comparison.json").write_text(
                json.dumps(self.comparison, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                encoding="utf-8",
            )
        else:
            (self.run_dir / "latency.json").write_text(
                json.dumps(measurements, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                encoding="utf-8",
            )

    def _rpc_endpoint(self) -> str:
        if self.harness is None:
            return ""
        return str(getattr(self.harness, "endpoint", None) or getattr(self.harness, "socket_path", "") or "")

    def _step_measure_rpc_latency(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        method = str(self._expand(step.get("method", "")))
        if not method:
            raise StepError(f"步驟 {idx}: measure_rpc_latency 缺少 method")
        samples = int(self._expand(step.get("samples", 0)))
        if samples <= 0:
            raise StepError(f"步驟 {idx}: measure_rpc_latency samples 必須為正整數")
        save_as = str(self._expand(step.get("save_as", method)))
        params = self._expand(step.get("params") or {})
        endpoint = self._rpc_endpoint()
        if not endpoint:
            raise StepError(f"步驟 {idx}: measure_rpc_latency 需要 daemon endpoint")
        timeout_s = float(step.get("timeout_s", 5.0))
        values: list[float] = []
        for n in range(samples):
            try:
                elapsed, resp = scenario_actions.rpc_roundtrip_ms(
                    endpoint, method, params, timeout_s=timeout_s, req_id=f"lat-{save_as}-{n}"
                )
            except (OSError, RuntimeError, ValueError) as exc:
                raise StepError(f"步驟 {idx}: measure_rpc_latency 第 {n} 筆 RPC 失敗：{exc}") from exc
            if step.get("require_ok", True) and resp.get("ok") is not True:
                raise StepError(f"步驟 {idx}: measure_rpc_latency {method} 回應非 ok：{resp}")
            values.append(elapsed)
        slot = self._measurement_slot()
        slot.setdefault("latency_samples_ms", {})[save_as] = values
        slot.setdefault("latency_method", {})[save_as] = {
            "kind": "rpc_roundtrip",
            "method": method,
            "transport": "direct_ndjson_socket",
            "includes_connect": True,
            "samples": samples,
        }
        return {"ok": True, "save_as": save_as, **scenario_actions.summarize_samples(values)}

    def _daemon_timing_records(self, timing_path: str) -> list[dict[str, Any]] | None:
        status = self._cli(["daemon", "status"], timeout=5.0)
        value = scenario_actions.json_path_get(status, timing_path)
        if scenario_actions.is_missing(value):
            return None
        if not isinstance(value, list):
            raise StepError(f"measure_event_latency: daemon status {timing_path} 不是列表：{value!r}")
        return [r for r in value if isinstance(r, dict)]

    # -- OD-39：slice21-l15-gaps.md #1／#3／#4／#5／#8／#9 的 runner 擴充（不改 bridge 工具樹）--

    PRE_DAEMON_ACTIONS = frozenset({"sleep", "op_begin", "external_open", "bridge_control", "dut_control"})
    # assert_any 的替代分支只能放無副作用的檢查（失敗分支不得留下 UART／daemon 副作用）
    _ASSERT_ANY_ACTIONS = frozenset({"assert_when", "assert_value", "assert_any", "assert_wal_tx_total", "assert_wal_window",
                                     "assert_wire_tx_window",
                                     "query_dut_generation", "assert_wal_meta", "assert_wal_marker",
                                     "assert_wire_absent", "wait_cli_until", "wait_state"})

    def _run_pre_daemon_steps(self, steps: list[dict[str, Any]]) -> None:
        """daemon 啟動前步驟（gaps #1／#3／#8）：只接受不需 daemon 的動作，其餘 fail-closed。"""
        for i, step in enumerate(steps):
            action = step.get("action")
            if action not in self.PRE_DAEMON_ACTIONS:
                raise StepError(f"pre_daemon_steps[{i}]: 動作 '{action}' 需要 daemon，不可置於 pre_daemon_steps"
                                f"（允許：{sorted(self.PRE_DAEMON_ACTIONS)}）")
            self._exec_step(step, step_idx=9000 + i)

    @staticmethod
    def _condition_holds(value: Any, step: dict[str, Any], expand: Any) -> bool:
        if "equals" in step:
            return value == expand(step["equals"])
        if "in" in step:
            return value in expand(step["in"])
        if "matches" in step:
            return value is not None and re.search(str(expand(step["matches"])), str(value)) is not None
        raise StepError("條件須提供 equals／in／matches 其一")

    def _step_assert_when(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """條件式斷言（gaps #4）：依 `value`（已展開）是否符合條件，執行 `then` 或 `else` 分支。"""
        raw = step.get("value")
        value = self._lookup_var_path(raw[1:-1]) if isinstance(raw, str) and raw.startswith("{") and raw.endswith("}") \
            else self._expand(raw)
        branch = "then" if self._condition_holds(value, step, self._expand) else "else"
        for i, sub in enumerate(step.get(branch) or []):
            self._exec_step(sub, step_idx=idx * 100 + i)
        return {"branch": branch, "value": value}

    def _step_assert_value(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """值斷言（gaps #4）：`value`（`{var.path}` 取原型別）須符合 equals／in／matches。"""
        raw = step.get("value")
        value = self._lookup_var_path(raw[1:-1]) if isinstance(raw, str) and raw.startswith("{") and raw.endswith("}") \
            else self._expand(raw)
        if not self._condition_holds(value, step, self._expand):
            raise StepError(f"步驟 {idx}: assert_value 不符：value={value!r}，條件="
                            f"{ {k: step[k] for k in ('equals', 'in', 'matches') if k in step} }")
        return {"value": value}

    def _lookup_var_path(self, path: str) -> Any:
        cur: Any = self.variables
        for part in path.split("."):
            if not isinstance(cur, dict) or part not in cur:
                raise StepError(f"assert_when：變數 {path!r} 不存在")
            cur = cur[part]
        return cur

    # assert_any 內 wait_cli_until 只允許的唯讀查詢（argv 前綴）
    _ASSERT_ANY_READONLY_CLI = (("session", "list"), ("session", "get-state"), ("session", "get"), ("cmd", "status"),
                                ("cmd", "get"), ("daemon", "status"))

    @classmethod
    def _assert_any_side_effects(cls, steps: Any) -> list[str]:
        """遞迴列出 assert_any 分支（含 then／else／of 巢狀）中的副作用動作（sol P5-3c4e051-2）；空列表表示可執行。"""
        bad: list[str] = []
        for sub in steps if isinstance(steps, list) else [steps]:
            if not isinstance(sub, dict):
                bad.append(repr(sub))
                continue
            action = sub.get("action")
            if action not in cls._ASSERT_ANY_ACTIONS:
                bad.append(str(action))
                continue
            if action == "wait_cli_until":
                argv = sub.get("argv")
                head = tuple(str(a) for a in argv[:2]) if isinstance(argv, list) else ()
                if head not in cls._ASSERT_ANY_READONLY_CLI:
                    bad.append(f"wait_cli_until{list(head)}")
            for key in ("then", "else"):
                bad.extend(cls._assert_any_side_effects(sub.get(key) or []))
            for alt in sub.get("of") or []:
                bad.extend(cls._assert_any_side_effects(alt))
        return bad

    def _step_assert_any(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """OR 斷言（gaps #5）：`of` 中任一替代分支全部通過即通過；全部失敗列出各分支錯誤。"""
        alternatives = step.get("of") or []
        errors: list[str] = []
        for a, alt in enumerate(alternatives):
            bad = self._assert_any_side_effects(alt)
            if bad:
                raise StepError(f"步驟 {idx}: assert_any 分支 {a} 含有副作用動作 {bad}")
        for a, alt in enumerate(alternatives):
            try:
                for i, sub in enumerate(alt):
                    self._exec_step(sub, step_idx=idx * 100 + a * 10 + i)
                return {"passed_alternative": a}
            except StepError as exc:
                errors.append(f"[{a}] {exc}")
        raise StepError(f"步驟 {idx}: assert_any 所有替代分支皆失敗：{errors or '（無分支）'}")

    def _wal_rows(self) -> list[dict[str, Any]]:
        rows: list[dict[str, Any]] = []
        wal_dir = self._wal_dir_path()
        paths = sorted(p for p in wal_dir.glob("raw.wal.ndjson.*")) + [wal_dir / "raw.wal.ndjson"]
        for path in paths:
            if not path.is_file():
                continue
            for line in path.read_text(encoding="utf-8").splitlines():
                if line.strip():
                    try:
                        rows.append(json.loads(line))
                    except json.JSONDecodeError:
                        continue
        return rows

    def _step_assert_wal_tx_total(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """聚合斷言（gaps #4）：同一 cmd_id 的 TX payload bytes 總和（含歸檔 WAL）與 lt／le／eq／ge／gt 比較。"""
        import base64
        import operator

        cmd_id = str(self._expand(step.get("cmd_id", "")))
        ops = {"lt": operator.lt, "le": operator.le, "eq": operator.eq, "ge": operator.ge, "gt": operator.gt}
        given = [(k, ops[k]) for k in ops if k in step]
        if not cmd_id or not given:
            raise StepError(f"步驟 {idx}: assert_wal_tx_total 需 cmd_id 與至少一個比較子（{sorted(ops)}）")
        total = sum(len(base64.b64decode(r.get("payload_b64") or "")) for r in self._wal_rows()
                    if r.get("dir") == "TX" and r.get("cmd_id") == cmd_id)
        for key, fn in given:
            bound = int(self._expand(step[key]))
            if not fn(total, bound):
                raise StepError(f"步驟 {idx}: assert_wal_tx_total({cmd_id}) 總和 {total} 不符 {key} {bound}")
        out = {"cmd_id": cmd_id, "tx_bytes": total}
        if step.get("save_as"):
            self.variables[str(step["save_as"])] = out
        return out

    def _step_assert_wire_tx_window(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """wire TX 窗口斷言（sol P5-3c4e051-1）：以 op 窗口兩端 settled 快照的 `serial_read` 差值獨立計量 daemon 實際
        寫出的 bytes，要求等於該 cmd_id 的 WAL TX 總和（漏記／錯置 cmd_id 即紅），再以 wire 計量套 lt／le／eq／ge／gt。"""
        import base64
        import operator

        op_id = str(self._expand(step.get("op_id", "")))
        cmd_id = str(self._expand(step.get("cmd_id", "")))
        ops = {"lt": operator.lt, "le": operator.le, "eq": operator.eq, "ge": operator.ge, "gt": operator.gt}
        given = [(k, ops[k]) for k in ops if k in step]
        if not op_id or not cmd_id:
            raise StepError(f"步驟 {idx}: assert_wire_tx_window 需 op_id 與 cmd_id")
        win = self._ops.get(op_id) or {}
        if "start" not in win or "end" not in win:
            raise StepError(f"步驟 {idx}: assert_wire_tx_window 找不到已結案的 op '{op_id}'")
        offsets = []
        for edge in ("start", "end"):
            snap = win[edge] or {}
            off = ((snap.get("wire") or {}).get("offsets") or {}).get("serial_read")
            if snap.get("settled") is not True or not isinstance(off, int):
                raise StepError(f"INSUFFICIENT_EVIDENCE: 步驟 {idx}: assert_wire_tx_window op '{op_id}' {edge} 快照未 settled：{snap}")
            offsets.append(off)
        wire_tx = offsets[1] - offsets[0]
        wal_tx = sum(len(base64.b64decode(r.get("payload_b64") or "")) for r in self._wal_rows()
                     if r.get("dir") == "TX" and r.get("cmd_id") == cmd_id)
        if wire_tx != wal_tx:
            raise StepError(f"步驟 {idx}: assert_wire_tx_window({op_id}) wire serial_read {wire_tx} bytes ≠ "
                            f"cmd_id {cmd_id} 的 WAL TX {wal_tx} bytes")
        for key, fn in given:
            bound = int(self._expand(step[key]))
            if not fn(wire_tx, bound):
                raise StepError(f"步驟 {idx}: assert_wire_tx_window({op_id}) wire {wire_tx} bytes 不符 {key} {bound}")
        out = {"cmd_id": cmd_id, "op_id": op_id, "wire_tx_bytes": wire_tx, "wal_tx_bytes": wal_tx}
        if step.get("save_as"):
            self.variables[str(step["save_as"])] = out
        return out

    def _step_assert_wal_window(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """WAL 窗口斷言（gaps #9）：op 窗口（CLOCK_MONOTONIC）內，指定 COM 不得有 `forbid_dirs` 方向的 WAL 紀錄。

        Python 與 Rust daemon 皆不寫狀態轉移 META；「窗口內該 COM 無 RX／TX」即 daemon 未開埠、未進入
        ATTACHING／READY 的必要證據（以 WAL 紀錄替代計畫所稱的狀態 META，見 slice21-l15-gaps.md #9）。
        """
        op_id = str(self._expand(step.get("op_id", "")))
        win = self._ops.get(op_id) or {}
        if "start_mono_ns" not in win or "end_mono_ns" not in win:
            raise StepError(f"步驟 {idx}: assert_wal_window 找不到已結案的 op '{op_id}'")
        com = str(self._expand(step.get("com", "COM0")))
        dirs = set(self._expand(step.get("forbid_dirs") or ["RX", "TX"]))
        hits = [r for r in self._wal_rows()
                if r.get("com") == com and r.get("dir") in dirs
                and win["start_mono_ns"] <= int(r.get("mono_ts_ns") or -1) <= win["end_mono_ns"]]
        if hits:
            raise StepError(f"步驟 {idx}: assert_wal_window({op_id}) 窗口內出現 {com} 的 {sorted(dirs)} 紀錄："
                            f"seq={[r.get('seq') for r in hits][:10]}")
        return {"op_id": op_id, "records": 0}

    def _step_assert_wire_offsets(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """絕對 wire offset 斷言（gaps #1／#3）：取 settled 快照，`observation` 的累計 offset 須等於 `equals`。

        窗口自 daemon 啟動前起算時（pre_daemon_steps），起點快照因 DUT 輸出暫存於 bridge 而無法 settled；
        daemon 存在前不可能有 serial_read，故以「目前絕對 serial_read == 0」證明自 daemon 啟動起零 TX。
        """
        obs = str(self._expand(step.get("observation", "serial_read")))
        want = int(self._expand(step.get("equals", 0)))
        snap = self._bridge_snapshot(settle=True)
        if not snap or snap.get("settled") is not True:
            raise StepError(f"INSUFFICIENT_EVIDENCE: 步驟 {idx}: assert_wire_offsets 快照未 settled：{snap}")
        got = ((snap.get("wire") or {}).get("offsets") or {}).get(obs)
        if got != want:
            raise StepError(f"步驟 {idx}: assert_wire_offsets {obs}={got}，期望 {want}")
        return {"observation": obs, "offset": got}

    def _step_query_dut_generation(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        """DUT generation 查詢（gaps #5）：wire.ndjson 紀錄的最大 dut_generation；可附 expect。"""
        wire = self._evidence_dir_path() / "wire.ndjson"
        gens: list[int] = []
        if wire.is_file():
            for line in wire.read_text(encoding="utf-8").splitlines():
                try:
                    g = json.loads(line).get("dut_generation")
                except (json.JSONDecodeError, AttributeError):
                    continue
                if isinstance(g, int) and not isinstance(g, bool):
                    gens.append(g)
        if not gens:
            raise StepError(f"INSUFFICIENT_EVIDENCE: 步驟 {idx}: query_dut_generation 於 wire.ndjson 找不到 dut_generation")
        out = {"dut_generation": max(gens)}
        save_as = step.get("save_as")
        if save_as:
            self.variables[str(save_as)] = out
        expect = step.get("expect")
        if expect is not None:
            errors = check_expect(out, self._expand(expect))
            if errors:
                raise StepError(f"步驟 {idx}: query_dut_generation 期望不符：{errors}")
        return out

    def _step_measure_event_latency(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        event = str(self._expand(step.get("event", "")))
        try:
            contract = scenario_actions.load_event_latency_contract()
        except (OSError, RuntimeError) as exc:
            raise StepError(f"步驟 {idx}: measure_event_latency 無法讀取 event_latency 契約：{exc}") from exc
        events = {str(e.get("event")): e for e in contract.get("events") or [] if isinstance(e, dict)}
        if event not in events:
            raise StepError(f"步驟 {idx}: measure_event_latency 的 event '{event}' 不在契約 {sorted(events)}")
        spec = events[event]
        load = str(self._expand(step.get("load", "idle")))
        if load not in ("idle", "flood"):
            raise StepError(f"步驟 {idx}: measure_event_latency load 必須為 idle 或 flood")
        samples = int(self._expand(step.get("samples", contract.get("samples_per_run", 0))))
        if samples <= 0:
            raise StepError(f"步驟 {idx}: measure_event_latency samples 必須為正整數")
        save_as = str(self._expand(step.get("save_as", f"{event}-{load}")))
        if self.harness is None:
            raise StepError(f"步驟 {idx}: measure_event_latency 需要 harness（daemon status 計時欄位）")
        # daemon 端點：以 test-fakes build 的 daemon status 計時欄位取得 accept_point／complete_point（mono ns）
        timing_path = str(self._expand(step.get("timing_path", f"test_fakes.event_latency.{event}")))
        trigger = step.get("trigger") or []
        sample_timeout_s = float(step.get("sample_timeout_s", 5.0))
        load_before = scenario_actions.host_load()
        values: list[float] = []
        for n in range(samples):
            before = self._daemon_timing_records(timing_path)
            seen = len(before) if before is not None else 0
            for si, sub in enumerate(trigger):
                self._exec_step(sub, step_idx=idx * 100000 + n * 100 + si)
            deadline = time.monotonic() + sample_timeout_s
            records: list[dict[str, Any]] | None = before
            while time.monotonic() < deadline:
                records = self._daemon_timing_records(timing_path)
                if records is not None and len(records) > seen:
                    break
                time.sleep(0.05)
            if records is None:
                raise StepError(
                    f"步驟 {idx}: INSUFFICIENT_EVIDENCE: daemon status 無 {timing_path} 計時欄位（需 test-fakes build）"
                )
            if len(records) <= seen:
                raise StepError(f"步驟 {idx}: measure_event_latency 第 {n} 筆在 {sample_timeout_s}s 內未出現新計時紀錄")
            rec = records[-1]
            accept, complete = rec.get("accept_mono_ns"), rec.get("complete_mono_ns")
            if type(accept) is not int or type(complete) is not int or complete < accept:
                raise StepError(f"步驟 {idx}: INSUFFICIENT_EVIDENCE: 計時紀錄格式無效：{rec}")
            values.append((complete - accept) / 1_000_000)
        load_after = scenario_actions.host_load()
        summary = scenario_actions.summarize_samples(values)
        limit = spec.get(f"max_ms_{load}")
        cpu = load_after.get("cpu_count")
        load1 = max(x for x in (load_before.get("loadavg_1min"), load_after.get("loadavg_1min"), 0.0) if x is not None)
        overloaded = isinstance(cpu, int) and load1 > cpu
        passed = (not overloaded) and isinstance(limit, (int, float)) and summary["max_ms"] is not None and summary["max_ms"] <= limit
        slot = self._measurement_slot()
        slot.setdefault("latency_samples_ms", {})[save_as] = values
        slot.setdefault("event_latency", {})[save_as] = {
            "event": event,
            "load": load,
            "method_revision": contract.get("method_revision"),
            "freeze_status": contract.get("freeze_status"),
            "gate_rule": contract.get("gate_rule"),
            "accept_point": spec.get("accept_point"),
            "complete_point": spec.get("complete_point"),
            "timing_path": timing_path,
            "max_ms_limit": limit,
            "max_ms": summary["max_ms"],
            "p99_ms": summary["p99_ms"],
            "samples": summary["count"],
            "host_load": {"before": load_before, "after": load_after},
            "run_void": overloaded,
            "passed": passed,
        }
        if overloaded:
            raise StepError(
                f"步驟 {idx}: INSUFFICIENT_EVIDENCE: 量測期間 loadavg {load1} > CPU 數 {cpu}，該輪作廢須重跑"
            )
        if not passed:
            raise StepError(f"步驟 {idx}: measure_event_latency {event}/{load} 最大值 {summary['max_ms']} ms 超過上限 {limit} ms")
        return {"ok": True, "save_as": save_as, **summary}

    def _step_wait_cli_until(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        argv_template = step.get("argv") or []
        argv = self._expand(argv_template)
        if not isinstance(argv, list) or not argv:
            raise StepError(f"步驟 {idx}: wait_cli_until 缺少 argv")
        json_path = str(self._expand(step.get("json_path", "")))
        if not json_path:
            raise StepError(f"步驟 {idx}: wait_cli_until 缺少 json_path")
        if "equals" in step:
            accepted = [self._expand(step["equals"])]
        elif "in" in step:
            accepted = list(self._expand(step["in"]))
        else:
            raise StepError(f"步驟 {idx}: wait_cli_until 須指定 equals 或 in")
        if self.harness is None:
            raise StepError(f"步驟 {idx}: wait_cli_until 需要 harness")
        timeout_s = float(self._expand(step.get("timeout_s", 15.0)))
        interval_s = float(self._expand(step.get("interval_s", 0.2)))
        cli_timeout = float(step.get("cli_timeout_s", 5.0))
        deadline = time.monotonic() + timeout_s
        last: dict[str, Any] = {}
        value: Any = None

        def _matched(res: dict[str, Any]) -> bool:
            found = scenario_actions.json_path_get(res, json_path)
            return not scenario_actions.is_missing(found) and found in accepted

        attempt = 0
        while True:
            last, final = self._cli(
                [str(a) for a in argv],
                timeout=cli_timeout,
                argv_template=argv_template,
                poll=PollSpec("wait_cli_until", attempt, _matched),
            )
            attempt += 1
            value = scenario_actions.json_path_get(last, json_path)  # 只供逾時訊息顯示最後值
            if final:
                save_as = step.get("save_as")
                if save_as:
                    self.variables[str(save_as)] = last
                return last
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(interval_s, remaining))
        shown = "<缺少>" if scenario_actions.is_missing(value) else repr(value)
        raise StepError(
            f"步驟 {idx}: wait_cli_until 逾時 ({timeout_s}s)：{json_path} 期望 ∈ {accepted!r}，最後值 {shown}，最後回應：{last}"
        )

    # -- 各 action 實作 --

    def _step_wait_ready(self, step: dict[str, Any], idx: int) -> dict[str, Any] | None:
        assert self.harness is not None
        timeout_s = step.get("timeout_s", 15.0)
        selector = step.get("selector", "COM0")
        deadline = time.monotonic() + timeout_s
        last: dict[str, Any] = {}

        def _ready(res: dict[str, Any]) -> bool:
            return any(s.get("com") == selector and s.get("state") == "READY" for s in res.get("sessions") or [])

        attempt = 0
        while time.monotonic() < deadline:
            last, final = self._cli(["session", "list"], timeout=5.0, poll=PollSpec("wait_ready", attempt, _ready))
            attempt += 1
            if final:
                self._log(f"Session {selector} READY")
                return last
            time.sleep(0.3)
        raise StepError(f"步驟 {idx}: wait_ready 逾時 ({timeout_s}s)，最後回應: {last}")

    def _step_cli(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        assert self.harness is not None
        argv_template = step.get("argv", [])
        argv = self._expand(argv_template)
        self._require_resolved(argv, idx, "cli argv")
        timeout = step.get("timeout", 10.0)
        resp = self._cli(argv, timeout=timeout, argv_template=argv_template)
        self._log(f"CLI 回應: ok={resp.get('ok')}")

        # 儲存變數（save_as 可含 `{repeat.index}` 等參照，逐次另存）
        save_as = step.get("save_as")
        if save_as:
            save_as = str(self._expand(save_as))
            self._require_resolved(save_as, idx, "cli save_as")
            self.variables[save_as] = resp

        # 檢查 expect
        expect = step.get("expect")
        if expect:
            errors = check_expect(resp, self._expand(expect))
            if errors:
                raise StepError(f"步驟 {idx} (cli): {errors[0]}\n回應: {resp}")
        return resp

    def _step_wait_command_done(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        cmd_id = self._expand(step.get("cmd_id", ""))
        self._require_resolved(cmd_id, idx, "wait_command_done cmd_id")
        timeout_s = step.get("timeout_s", 10.0)
        deadline = time.monotonic() + timeout_s
        status_template = ["cmd", "status", "--cmd-id", step.get("cmd_id", "")]

        def _done(res: dict[str, Any]) -> bool:
            # done／error／canceled／pending_human 都是正常終態（error 不是步驟失敗；
            # pending_human 為 human 行卡住時的非錯誤結果，issue 364）
            return (res.get("command") or {}).get("status") in {"done", "error", "canceled", "pending_human"}

        attempt = 0
        while time.monotonic() < deadline:
            st, final = self._cli(
                ["cmd", "status", "--cmd-id", cmd_id],
                timeout=5.0,
                argv_template=status_template,
                poll=PollSpec("wait_command_done", attempt, _done),
            )
            attempt += 1
            if final:
                command = st.get("command") or {}
                self._log(f"命令 {cmd_id} 完成: {command.get('status')}")
                return st
            time.sleep(0.2)
        raise StepError(f"步驟 {idx}: wait_command_done 逾時 ({timeout_s}s)，cmd_id={cmd_id}")

    def _step_parallel(self, step: dict[str, Any], idx: int) -> None:
        sub_steps = step.get("steps", [])
        errors: list[str] = []
        lock = threading.Lock()
        # 子執行緒的 op 脈絡從空開始；parent_op_id 直接取本 parallel 步驟的 op_id（BR-F1，不由 step_index 推算）
        parallel_op_id = self._op_context().get("op_id")

        def _run_sub(sub: dict[str, Any], sub_idx: int) -> None:
            try:
                self._exec_step(sub, step_idx=idx * 100 + sub_idx, parent_op_id=parallel_op_id)
            except Exception as exc:
                with lock:
                    errors.append(f"{type(exc).__name__}: {exc}")

        threads = [
            threading.Thread(target=_run_sub, args=(s, i), daemon=True)
            for i, s in enumerate(sub_steps)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=30.0)
            if t.is_alive():
                with lock:
                    errors.append(f"子步驟 {t.name} 超過 30 秒仍在執行")

        if errors:
            raise StepError(f"步驟 {idx} (parallel): {'; '.join(errors)}")

    def _step_attach_console(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        selector = step.get("selector", "COM0")
        label = step.get("label", "func-test-console")
        existing_ids: set[str] = set()
        if os.name == "nt":
            existing = self._cli(["session", "console-list", "--selector", selector])
            existing_ids = {str(row.get("client_id")) for row in existing.get("consoles", []) if row.get("client_id")}
        resp = self._cli(["session", "console-attach", "--selector", selector, "--label", label])
        if not resp.get("ok"):
            raise StepError(f"步驟 {idx}: attach_console 失敗: {resp}")

        if resp.get("transport") == "tcp":
            endpoint = str(resp.get("endpoint") or resp.get("vtty") or "")
            if not endpoint:
                raise StepError(f"步驟 {idx}: Windows console attach 未回傳 TCP endpoint")
            telnet = TelnetConsole(endpoint)
            deadline = time.monotonic() + 3.0
            client_id = ""

            def _new_client_id(res: dict[str, Any]) -> str:
                for row in res.get("consoles", []):
                    value = row.get("client_id")
                    if value and str(value) not in existing_ids:
                        return str(value)
                return ""

            def _listed(res: dict[str, Any]) -> bool:
                return _new_client_id(res) != ""

            attempt = 0
            while time.monotonic() < deadline:
                listed, final = self._cli(
                    ["session", "console-list", "--selector", selector],
                    poll=PollSpec("attach_console.console_list", attempt, _listed),
                )
                attempt += 1
                if final:
                    client_id = _new_client_id(listed)
                    break
                time.sleep(0.05)
            if not client_id:
                telnet.close()
                raise StepError(f"步驟 {idx}: Telnet 連線後無法從 console-list 找到 client_id")
            telnet.client_id = client_id
            telnet.label = label
            handle: ConsoleHandle | TelnetConsole = telnet
        else:
            client_id = str(resp.get("client_id") or "")
            if not client_id:
                raise StepError(f"步驟 {idx}: console-attach 未回傳 client_id: {resp}")
            handle = ConsoleHandle(
                client_id=client_id,
                vtty=str(resp.get("vtty") or ""),
                label=label,
            )
            try:
                handle.open_fd()
            except OSError as exc:
                raise StepError(f"步驟 {idx}: 無法開啟 console PTY：{exc}") from exc
        self.console_handles[handle.client_id] = handle
        self._log(f"Console attached: {handle.client_id} → {handle.vtty}")

        save_as = step.get("save_as")
        if save_as:
            self.variables[save_as] = {
                "client_id": handle.client_id,
                "vtty": handle.vtty,
            }

    def _step_console_write(self, step: dict[str, Any], idx: int) -> None:
        console_id = self._expand(step.get("console_id", ""))
        handle = self.console_handles.get(console_id)
        if handle is None:
            raise StepError(f"步驟 {idx}: console_id '{console_id}' 不存在")
        raw_value = step.get("input_raw")
        data: str | bytes = parse_input_raw(self._expand(raw_value)) if raw_value is not None else str(self._expand(step.get("input", "")))
        delay_ms = step.get("delay_ms", 0)
        if isinstance(handle, TelnetConsole):
            handle.write(
                data if isinstance(data, bytes) else data.encode("utf-8"),
                delay_ms=delay_ms,
            )
        else:
            console_write(handle, data, delay_ms=delay_ms)
        self._log(f"Console write: {data!r}")

    def _step_console_read(self, step: dict[str, Any], idx: int) -> None:
        console_id = self._expand(step.get("console_id", ""))
        handle = self.console_handles.get(console_id)
        if handle is None:
            raise StepError(f"步驟 {idx}: console_id '{console_id}' 不存在")
        timeout_s = step.get("timeout_s", 5.0)
        if isinstance(handle, TelnetConsole):
            output = handle.read(timeout_s=timeout_s).decode("utf-8", errors="replace")
        else:
            output = console_read(handle, timeout_s=timeout_s)
        self._log(f"Console read ({len(output)} bytes)")

        save_as = step.get("save_as")
        if save_as:
            self.variables[save_as] = {"output": output}

        expect = step.get("expect")
        if expect:
            errors = check_expect({"output": output}, {f"output": expect} if not isinstance(expect, dict) else {"output": expect})
            if errors:
                raise StepError(f"步驟 {idx} (console_read): {errors[0]}\n輸出: {output[:500]}")

    def _step_detach_console(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        console_id = self._expand(step.get("console_id", ""))
        selector = step.get("selector", "COM0")
        handle = self.console_handles.pop(console_id, None)
        resp = self._cli(
            ["session", "console-detach", "--selector", selector, "--client-id", console_id],
            argv_template=["session", "console-detach", "--selector", selector, "--client-id", step.get("console_id", "")],
        )
        if handle is not None:
            handle.close_fd()
        if not resp.get("ok"):
            raise StepError(f"步驟 {idx}: detach_console 失敗: {resp}")
        self._log(f"Console detached: {console_id}")

    def _step_assert_state(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        selector = step.get("selector", "COM0")
        resp = self._cli(["session", "list"])
        sessions = resp.get("sessions") or []
        target_session = None
        for s in sessions:
            if s.get("com") == selector:
                target_session = s
                break
        if target_session is None:
            raise StepError(f"步驟 {idx}: session {selector} 不存在")

        expect = step.get("expect", {})
        if "has_interactive" in expect:
            consoles_resp = self._cli(["session", "console-list", "--selector", selector])
            target_session["has_interactive"] = compute_has_interactive(consoles_resp.get("consoles") or [])
        errors = check_expect(target_session, self._expand(expect))
        if errors:
            raise StepError(f"步驟 {idx} (assert_state): {errors[0]}\nSession: {target_session}")

    def _step_assert_wal(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        selector = step.get("selector", "COM0")
        source = step.get("source", "cli")
        if source == "file":
            self._assert_wal_from_file(step, idx, selector)
            return
        if source != "cli":
            raise StepError(f"步驟 {idx}: assert_wal 的 source 只接受 cli 或 file，實際為 {source!r}")
        resp = self._cli(["log", "tail-raw", "--selector", selector, "--from-seq", "0", "--limit", "10000"])
        if not resp.get("ok"):
            raise StepError(f"步驟 {idx}: assert_wal tail-raw 失敗: {resp}")

        self._check_wal_expect(resp.get("records") or [], step.get("expect", {}), idx)

    def _assert_wal_from_file(self, step: dict[str, Any], idx: int, selector: str) -> None:
        """`source: file`：不呼叫 CLI，直接讀本 run 的 WAL 目錄。

        寫入可能還在途，讀檔與斷言整體重試到期限（`timeout_s`，預設 5 秒）；到期拋出最後一次的錯誤。
        現有斷言都是「至少有」類型，重試只等資料到齊，不會放寬判定。
        """
        # 不呼叫 CLI 就無法解析 alias 或 session id，只接受 COM 編號。
        if not re.fullmatch(r"COM\d+", str(selector)):
            raise StepError(f"步驟 {idx}: assert_wal source=file 的 selector 須為 COMn，實際為 {selector!r}")
        expect = step.get("expect", {})
        deadline = time.monotonic() + float(step.get("timeout_s", 5.0))
        while True:
            try:
                try:
                    records = read_wal_records(self._wal_dir_path(), selector)
                except StepError as exc:
                    raise StepError(f"步驟 {idx}: assert_wal source=file {exc}") from exc
                self._check_wal_expect(records, expect, idx)
                return
            except StepError:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise
            time.sleep(min(0.1, remaining))

    def _check_wal_expect(self, records: list[dict[str, Any]], expect: dict[str, Any], idx: int) -> None:
        """`assert_wal` 的斷言本體；`cli` 與 `file` 兩種來源共用。"""
        if "min_tx_count" in expect:
            tx_count = sum(1 for r in records if r.get("dir") == "TX")
            threshold = expect["min_tx_count"]
            if isinstance(threshold, dict):
                threshold = threshold.get("gte", 0)
            if tx_count < threshold:
                raise StepError(f"步驟 {idx}: TX 記錄數 {tx_count} < {threshold}")

        if "has_source" in expect:
            sources = {r.get("source") for r in records if r.get("dir") == "TX"}
            for expected_src in expect["has_source"]:
                if expected_src not in sources:
                    raise StepError(f"步驟 {idx}: WAL 缺少 source '{expected_src}'，有: {sources}")

        if "any_tx_contains_raw" in expect:
            expected = expect["any_tx_contains_raw"]
            source_prefix = expect.get("tx_source_prefix")
            if not check_wal_tx_contains_raw(records, expected, tx_source_prefix=source_prefix):
                raise StepError(f"步驟 {idx}: WAL TX 未包含所有指定 raw payload，source prefix={source_prefix!r}")

        self._log(f"WAL 驗證通過 ({len(records)} records)")

    def _step_sleep(self, step: dict[str, Any], _idx: int) -> None:
        seconds = step.get("seconds", 1.0)
        self._log(f"等待 {seconds}s")
        time.sleep(seconds)

    def _step_inject_device_event(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        event = step.get("event", "remove")
        self.harness.device_event(event)
        self._log(f"裝置事件：{event}")

    def _step_target_stop(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        duration_s = step.get("duration_s", 5.0)
        self.harness.pause_target(duration_s)
        self._log(f"Target 暫停回應 {duration_s}s")

    def _step_repeat(self, step: dict[str, Any], idx: int) -> None:
        """重複執行子步驟；子步驟內可用 `{repeat.index}`（1 起算），迴圈結束後還原外層同名變數。"""
        count = step.get("count", 1)
        sub_steps = step.get("steps", [])
        missing = object()
        outer = self.variables.get("repeat", missing)
        try:
            for iteration in range(count):
                self._log(f"Repeat {iteration + 1}/{count}")
                self.variables["repeat"] = {"index": iteration + 1}
                for si, sub in enumerate(sub_steps):
                    self._exec_step(sub, step_idx=idx * 1000 + iteration * 100 + si)
        finally:
            if outer is missing:
                self.variables.pop("repeat", None)
            else:
                self.variables["repeat"] = outer

    def _step_shell(self, step: dict[str, Any], idx: int) -> None:
        cmd = self._expand(step.get("cmd", ""))
        timeout = step.get("timeout", 10.0)
        result = subprocess.run(
            cmd,
            shell=True,
            timeout=timeout,
            capture_output=True,
            text=True,
            cwd=self.harness.root if self.harness else ROOT_DIR,
            env=self.harness.env if self.harness else None,
        )
        if result.returncode != 0:
            raise StepError(
                f"步驟 {idx} (shell): 命令失敗 rc={result.returncode}\n"
                f"stdout: {result.stdout}\nstderr: {result.stderr}"
            )
        self._log(f"Shell OK: {cmd[:60]}")

    def _step_target_emit(self, step: dict[str, Any], idx: int) -> None:
        assert self.harness is not None
        payload = str(self._expand(step.get("payload", "")))
        self.harness.target_emit(payload.encode("utf-8"))
        self._log(f"target_emit: {repr(payload[:40])}")

    def _step_wait_for_file(self, step: dict[str, Any], idx: int) -> None:
        path = self._expand(step.get("path", ""))
        timeout_s = step.get("timeout_s", 5.0)
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if os.path.exists(path):
                self._log(f"檔案出現: {path}")
                return
            time.sleep(0.1)
        raise StepError(f"步驟 {idx}: 等待檔案逾時 {timeout_s}s: {path}")

    def _step_write_file(self, step: dict[str, Any], idx: int) -> None:
        path = pathlib.Path(str(self._expand(step.get("path", ""))))
        raw_content = str(step.get("content", ""))
        if path.suffix.lower() == ".json":
            try:
                json_content = json.loads(raw_content)
            except json.JSONDecodeError:
                content = str(self._expand(raw_content))
            else:
                expanded = self._expand(json_content)
                content = json.dumps(expanded, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        else:
            content = str(self._expand(raw_content))
        if not str(path):
            raise StepError(f"步驟 {idx}: write_file 缺少 path")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def _step_wait_state(self, step: dict[str, Any], idx: int) -> dict[str, Any]:
        assert self.harness is not None
        selector = str(self._expand(step.get("selector", "COM0")))
        expected = str(self._expand(step.get("state", "")))
        accepted = self._expand(step.get("accept", [expected])) if expected else []
        field = step.get("field")
        expected_val = step.get("value")
        timeout_s = float(step.get("timeout_s", 15.0))
        deadline = time.monotonic() + timeout_s
        last: dict[str, Any] = {}

        def _session_matches(session: dict[str, Any]) -> bool:
            if session.get("com") != selector:
                return False
            if accepted and session.get("state") not in accepted:
                return False
            if field is not None:
                val = session.get(field)
                if expected_val is None and val is not None:
                    return False
                if expected_val is not None and val != expected_val:
                    return False
            return True

        def _reached(res: dict[str, Any]) -> bool:
            return any(_session_matches(session) for session in res.get("sessions") or [])

        attempt = 0
        while time.monotonic() < deadline:
            last, final = self._cli(["session", "list"], timeout=5.0, poll=PollSpec("wait_state", attempt, _reached))
            attempt += 1
            if final:
                return last
            time.sleep(0.3)
        raise StepError(f"步驟 {idx}: wait_state 逾時 ({timeout_s}s)，期望 state={accepted}, field={field}:{expected_val}，最後回應：{last}")


# -- 主程式 --

def _write_summary_report(
    report_dir: pathlib.Path,
    results: list[dict[str, Any]],
    *,
    started_at: str,
    independent_cases: list[str] | None = None,
    secrets: list[str] | tuple[str, ...] = (),
    complete: bool = False,
    stage3_context: dict[str, Any] | None = None,
) -> pathlib.Path:
    """寫出 func-test-report.json（先寫暫存檔再原子取代，避免讀到半寫入的報告）。

    `complete=False` 為中途寫出（部分報告）；僅最後一次寫出傳 True。
    """
    summary = build_summary_report(results, independent_cases=independent_cases, started_at=started_at, complete=complete)
    summary = _scrub_sensitive(summary, tuple(secrets))
    if stage3_context is not None:
        summary["stage3_context"] = stage3_context
    report_dir.mkdir(parents=True, exist_ok=True)
    report_path = report_dir / "func-test-report.json"
    tmp_path = report_dir / "func-test-report.json.tmp"
    tmp_path.write_text(json.dumps(summary, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp_path, report_path)
    return report_path


def main(argv: list[str] | None = None) -> int:
    started_at = datetime.now(timezone.utc).isoformat()
    parser = argparse.ArgumentParser(description="serialwrap 功能測試執行器")
    parser.add_argument("--category", "-c", help="只執行指定分類")
    parser.add_argument("--case", "-t", help="只執行指定 test case（stem 名）")
    parser.add_argument("--repeat", "-r", type=int, default=0, help="覆寫重複次數")
    parser.add_argument("--verbose", "-v", action="store_true", help="詳細輸出")
    parser.add_argument("--list", "-l", action="store_true", help="只列出測試案例")
    parser.add_argument("--mode", choices=("pty", "bridge", "both"), default="pty")
    parser.add_argument("--dut-mode", choices=("local-process", "docker"), default="local-process")
    parser.add_argument("--dut-image")
    parser.add_argument("--report-dir", type=pathlib.Path)
    parser.add_argument("--selftest-report", type=pathlib.Path)
    parser.add_argument("--scenarios", action="store_true", help="載入情境案例（Task 11 格式）")
    parser.add_argument("--daemon-com")
    parser.add_argument("--bridge-com")
    parser.add_argument("--transport-mode", choices=("virtual_pty", "virtual_com0com", "physical_usb_uart"))
    args = parser.parse_args(argv)

    stage3_context: dict[str, Any] | None = None
    if "SW_STAGE3_RUN_CONTEXT" in os.environ:
        try:
            context_path = pathlib.Path(os.environ["SW_STAGE3_RUN_CONTEXT"])
            context_bytes = context_path.read_bytes()
            from tools.stage3.candidate_context import load_run_context_bytes

            context = dict(load_run_context_bytes(context_bytes))
            stage3_context = {
                "sha256": hashlib.sha256(context_bytes).hexdigest(),
                "context": context,
            }
        except Exception as exc:
            print(f"無法讀取或驗證 SW_STAGE3_RUN_CONTEXT：{type(exc).__name__}: {exc}", file=sys.stderr)
            return 2

    modes = ["pty", "bridge"] if args.mode == "both" else [args.mode]
    if args.scenarios and "bridge" not in modes:
        parser.error("--scenarios 僅支援 bridge 模式")
    if "bridge" in modes and args.selftest_report is None and not args.scenarios:
        parser.error("bridge 模式必須提供 --selftest-report")
    if "bridge" in modes and os.name == "nt":
        if not args.daemon_com or not args.bridge_com:
            parser.error("Windows bridge 模式必須提供 --daemon-com 與 --bridge-com")
        if args.transport_mode is None:
            parser.error("Windows bridge 模式必須明確提供 --transport-mode")
        if args.transport_mode not in {"virtual_com0com", "physical_usb_uart"}:
            parser.error("Windows bridge 模式只支援 virtual_com0com 或 physical_usb_uart")
    if args.dut_mode == "docker" and "bridge" in modes and not args.dut_image:
        parser.error("docker DUT 模式必須提供 --dut-image")
    transport_mode = args.transport_mode or ("virtual_com0com" if os.name == "nt" else "virtual_pty")
    report_dir = (args.report_dir or (pathlib.Path.home() / "b-log" / "func-test-reports" / time.strftime("%y%m%d-%H%M%S"))).expanduser()

    cases_dir = FUNC_TEST_DIR / "cases"
    scenarios_dir = FUNC_TEST_DIR / "scenarios"
    if args.scenarios:
        test_cases = discover_test_cases(scenarios_dir, category=args.category, case_name=args.case)
        if not test_cases:
            test_cases = discover_test_cases(cases_dir, category=args.category, case_name=args.case)
    else:
        test_cases = discover_test_cases(cases_dir, category=args.category, case_name=args.case)

    if not test_cases:
        print("找不到符合條件的測試案例。")
        return 1

    if args.list:
        print(f"共 {len(test_cases)} 個測試案例：\n")
        for tc in test_cases:
            tags = ", ".join(tc.tags) if tc.tags else "-"
            print(f"  [{tc.severity:>8}] {tc.name:<40} ({tc.category}) tags=[{tags}]")
            if tc.description:
                print(f"           {tc.description}")
        return 0

    results: list[dict[str, Any]] = []
    report_secrets: list[str] = []

    print(f"\n═══ serialwrap 功能測試 ═══")
    print(f"測試案例: {len(test_cases)}；模式: {', '.join(modes)}\n")

    for tc in test_cases:
        repeat = args.repeat if args.repeat > 0 else tc.repeat
        for mode in modes:
            for iteration in range(repeat):
                label = tc.name if repeat == 1 else f"{tc.name} (#{iteration + 1})"
                print(f"  ▶ {label} [{mode}] ...", end=" ", flush=True)
                runner = TestRunner(
                    tc,
                    verbose=args.verbose,
                    mode=mode,
                    report_dir=report_dir,
                    run_index=iteration,
                    selftest_report=args.selftest_report,
                    dut_mode=args.dut_mode,
                    dut_image=args.dut_image,
                    daemon_com=args.daemon_com,
                    bridge_com=args.bridge_com,
                    transport_mode=transport_mode,
                    stage3_context=stage3_context,
                )
                if mode == "pty" and os.name == "nt":
                    runner.last_result = runner._result("SKIP", "cap_missing:posix_pty")
                    runner._write_manifest(None, None)
                    ok, msg = False, "SKIP: cap_missing:posix_pty"
                elif mode == "bridge" and not tc.bridge.get("applicable", False):
                    runner.last_result = runner._result("SKIP", "bridge.applicable=false")
                    runner._write_manifest(None, None)
                    ok, msg = False, "SKIP: bridge.applicable=false"
                elif mode == "bridge" and os.name != "nt" and "windows_com" in (tc.scenario or {}).get("capabilities", []):
                    runner.last_result = runner._result("SKIP", "cap_missing:windows_com")
                    runner._write_manifest(None, None)
                    ok, msg = False, "SKIP: cap_missing:windows_com"
                elif mode == "bridge" and os.name == "nt" and "by_id_link" in tc.bridge.get("windows_caps", []):
                    runner.last_result = runner._result("SKIP", "cap_missing:by_id_link")
                    runner._write_manifest(None, None)
                    ok, msg = False, "SKIP: cap_missing:by_id_link"
                else:
                    try:
                        ok, msg = runner.run()
                    except Exception as exc:
                        # runner 自身的未預期例外：該案沒有完整證據，記為 INSUFFICIENT_EVIDENCE 並繼續其餘案例；
                        # 不得讓單一案例中止整次執行（報告必須於每案結束後寫出）。
                        msg = f"INSUFFICIENT_EVIDENCE: runner 例外（{type(exc).__name__}）：{exc}"
                        runner.last_result = runner._result("INSUFFICIENT_EVIDENCE", msg)
                        ok = False
                if args.verbose:
                    print()
                v = runner.last_result.get("verdict")
                if v == "PASS":
                    print("✅ PASS")
                elif v == "SKIP":
                    print(f"⚠️ SKIP: {msg}")
                else:
                    print(f"❌ {v or 'FAIL'}: {msg}")
                results.append(runner.last_result)
                if runner._secrets:
                    report_secrets.extend(secret.decode("utf-8", errors="replace") for secret in runner._secrets)
                # 每案結束即寫出（原子取代）：後續案例若中止，已完成案例的報告仍存在。
                _write_summary_report(
                    report_dir, results, started_at=started_at, secrets=report_secrets,
                    stage3_context=stage3_context,
                )

    report_path = _write_summary_report(
        report_dir,
        results,
        started_at=started_at,
        independent_cases=[tc.name for tc in test_cases],
        secrets=report_secrets,
        complete=True,
        stage3_context=stage3_context,
    )
    passed = sum(item.get("verdict") == "PASS" for item in results)
    skipped = sum(item.get("verdict") == "SKIP" for item in results)
    failed = len(results) - passed - skipped

    print(f"\n═══ 結果 ═══")
    print(f"通過: {passed}  跳過: {skipped}  非通過: {failed}  合計: {len(results)}")
    print(f"報告: {report_path}")
    # SKIP 亦屬非 PASS：Task 10 契約為「任一 verdict ≠ PASS → exit 1」，跳過不得計為通過。
    return 1 if (failed or skipped) else 0


if __name__ == "__main__":
    raise SystemExit(main())
