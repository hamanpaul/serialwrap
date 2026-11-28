"""F4／issue 300：同一 manager 裝置快照下的短暫 USB 斷線自動接回。"""
from __future__ import annotations

import subprocess
import time
from typing import Any

from realhw.harness import CaseResult

from ..harness import Case, register


_DUT_COM = "COM20"
_DUT_PAIR = "COM20:COM21"
_CONSOLE_PAIR = "COM22:COM23"
_NOT_FOUND = "ATTACH_FAILED:FileNotFoundError"


def _control(ctx: Any, action: str) -> str | None:
    argv = ctx.cfg.get("com0com_control_argv")
    if not isinstance(argv, list) or not argv or not all(isinstance(arg, str) for arg in argv):
        return "testbed 未設定 com0com_control_argv"
    try:
        completed = subprocess.run(
            [
                *argv,
                action,
                "--dut-pair",
                _DUT_PAIR,
                "--console-pair",
                _CONSOLE_PAIR,
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return f"com0com 控制命令 {action} 失敗：{exc!r}"
    ctx.note(
        f"com0com-{action}.txt",
        f"returncode={completed.returncode}\nstdout={completed.stdout}\nstderr={completed.stderr}\n",
    )
    if completed.returncode != 0:
        return f"com0com 控制命令 {action} 回傳 {completed.returncode}"
    return None


def _session(ctx: Any, name: str) -> dict[str, Any]:
    session = ctx.sw.session(_DUT_COM)
    ctx.note(name, str(session))
    return session


def _run(ctx: Any) -> CaseResult:
    before = _session(ctx, "session-before.json")
    if before.get("state") != "READY":
        return CaseResult(
            "SKIP",
            reason=f"{_DUT_COM} 未處於 READY，無法開始 USB 短暫斷線回歸",
            category="environment",
            reason_code="board_not_ready",
        )
    device_by_id = before.get("device_by_id")
    if not device_by_id:
        return CaseResult(
            "SKIP",
            reason=f"{_DUT_COM} session 未提供裝置識別，無法確認同一裝置",
            category="environment",
            reason_code="device_identity_unavailable",
        )
    if not isinstance(ctx.cfg.get("com0com_control_argv"), list):
        return CaseResult(
            "SKIP",
            reason="testbed 未設定僅操作指定虛擬 COM pair 的 com0com_control_argv",
            category="environment",
            reason_code="com0com_control_unavailable",
        )

    disconnected = False
    result: CaseResult | None = None
    try:
        control_error = _control(ctx, "disconnect")
        if control_error:
            result = CaseResult(
                "FAIL",
                reason=control_error,
                category="environment",
                reason_code="com0com_disconnect_failed",
            )
        else:
            disconnected = True
            deadline = time.monotonic() + 15.0
            failed_session: dict[str, Any] = {}
            while time.monotonic() < deadline:
                failed_session = _session(ctx, "session-disconnected.json")
                if (
                    failed_session.get("state") == "DETACHED"
                    and failed_session.get("last_error") == _NOT_FOUND
                    and failed_session.get("device_by_id") == device_by_id
                ):
                    break
                time.sleep(0.1)
            else:
                result = CaseResult(
                    "SKIP",
                    reason=(
                        "未觀察到同一裝置快照下的 DETACHED／"
                        f"last_error={_NOT_FOUND}；此輪不構成 issue 300 的有效重現"
                    ),
                    category="environment",
                    reason_code="not_found_window_not_observed",
                )

            if result is None:
                control_error = _control(ctx, "reconnect")
                if control_error:
                    result = CaseResult(
                        "FAIL",
                        reason=control_error,
                        category="environment",
                        reason_code="com0com_reconnect_failed",
                    )
                else:
                    disconnected = False
                    timeouts = ctx.cfg.get("timeouts") or {}
                    ready_deadline = time.monotonic() + max(
                        180.0, float(timeouts.get("ready_wait_s", 180))
                    )
                    baseline_attempts = int(failed_session.get("reprobe_attempts") or 0)
                    retry_observed = False
                    last_session = failed_session
                    recovery_samples: list[dict[str, Any]] = []
                    while time.monotonic() < ready_deadline:
                        last_session = _session(ctx, "session-recovery.json")
                        recovery_samples.append(
                            {
                                "state": last_session.get("state"),
                                "last_error": last_session.get("last_error"),
                                "reprobe_attempts": last_session.get("reprobe_attempts"),
                                "device_by_id": last_session.get("device_by_id"),
                            }
                        )
                        if last_session.get("device_by_id") != device_by_id:
                            result = CaseResult(
                                "FAIL",
                                reason="接回後 session 綁定的裝置識別已改變",
                                category="test",
                                reason_code="device_identity_changed",
                            )
                            break
                        attempts = int(last_session.get("reprobe_attempts") or 0)
                        if attempts > baseline_attempts:
                            retry_observed = True
                        if last_session.get("state") == "READY":
                            if not retry_observed:
                                result = CaseResult(
                                    "FAIL",
                                    reason="session 回到 READY 前未觀察到 reprobe_attempts 增加，無法證明由自動重試接回",
                                    category="test",
                                    reason_code="automatic_retry_not_observed",
                                )
                                break
                            command = ctx.sw.submit_and_wait(
                                _DUT_COM,
                                "echo I300_USB_REATTACHED",
                                cmd_timeout=float(timeouts.get("cmd_timeout_s", 12)),
                            )
                            ctx.note("command-after-reattach.json", str(command))
                            if (
                                command.get("status") == "done"
                                and "I300_USB_REATTACHED" in str(command.get("stdout") or "")
                            ):
                                result = CaseResult("PASS")
                            else:
                                result = CaseResult(
                                    "FAIL",
                                    reason=f"自動接回後 command.submit 未完成：{command!r}",
                                    category="test",
                                    reason_code="command_submit_after_reattach_failed",
                                )
                            break
                        time.sleep(0.1)
                    ctx.note("session-recovery-samples.txt", str(recovery_samples))
                    if result is None:
                        result = CaseResult(
                            "FAIL",
                            reason=(
                                "重接 COM pair 後未於 TestPilot 等待上限內恢復 READY；"
                                f"最後狀態={last_session.get('state')!r}，"
                                f"last_error={last_session.get('last_error')!r}"
                            ),
                            category="test",
                            reason_code="session_not_ready_after_usb_reattach",
                        )
    finally:
        if disconnected:
            cleanup_error = _control(ctx, "reconnect")
            if cleanup_error:
                result = CaseResult(
                    "FAIL",
                    reason=f"清理時未能恢復 {_DUT_PAIR}：{cleanup_error}",
                    category="environment",
                    reason_code="com0com_cleanup_failed",
                )
    return result or CaseResult(
        "FAIL",
        reason="issue 300 case 未產生判定結果",
        category="test",
        reason_code="missing_case_result",
    )


register(
    Case(
        id="f4-usb-fast-reattach",
        family="F4",
        title="短暫 USB 斷線後精確 FileNotFoundError 會自動接回",
        run=_run,
        issues=("#300",),
        destructive=True,
        hints=(
            "僅能在 owner 核准的 com0com bench 執行；helper 介面需只中斷／恢復 DUT pair COM20:COM21，並保留 console pair COM22:COM23。",
            "必須先觀察同一 manager 裝置識別的 DETACHED／ATTACH_FAILED:FileNotFoundError，再觀察 reprobe_attempts 增加、回 READY 與 command.submit 成功；未命中 NotFound 視窗會 SKIP，不算 PASS。",
            "硬體與 owner 實跑證據尚未取得，本 case 維持 BLOCKED-OWNER。",
        ),
    )
)
