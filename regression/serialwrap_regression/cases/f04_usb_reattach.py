"""F4／issue 300：同一 manager 裝置快照下的短暫 USB 斷線自動接回。"""
from __future__ import annotations

import json
import subprocess
import time
from typing import Any

from realhw.harness import CaseResult

from ..harness import Case, register


_DUT_COM = "COM20"
_DUT_PAIR = "COM20:COM21"
_CONSOLE_PAIR = "COM22:COM23"
_NOT_FOUND = "ATTACH_FAILED:FileNotFoundError"
_RECOVERY_SOURCE = "unverified-exclusive-bench"
_WATCHER_POLL_S = 1.0
_SAMPLE_GAP_LIMIT_S = 0.95


def _record_note(
    ctx: Any,
    name: str,
    content: str,
    *,
    evidence: dict[str, str] | None = None,
    note_counts: dict[str, int] | None = None,
) -> str:
    """寫入唯一 evidence 檔名，並保留 ctx.note 回傳的相對路徑。"""
    note_name = name
    if note_counts is not None:
        count = note_counts.get(name, 0)
        note_counts[name] = count + 1
        if count:
            stem, dot, suffix = name.rpartition(".")
            if dot:
                note_name = f"{stem or name}-{count + 1}.{suffix}"
            else:
                note_name = f"{name}-{count + 1}"
    path = ctx.note(note_name, content)
    if evidence is not None:
        evidence[note_name] = path
    return path


def _control(
    ctx: Any,
    action: str,
    *,
    evidence: dict[str, str] | None = None,
    note_counts: dict[str, int] | None = None,
) -> str | None:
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
    _record_note(
        ctx,
        f"com0com-{action}.txt",
        f"returncode={completed.returncode}\nstdout={completed.stdout}\nstderr={completed.stderr}\n",
        evidence=evidence,
        note_counts=note_counts,
    )
    if completed.returncode != 0:
        return f"com0com 控制命令 {action} 回傳 {completed.returncode}"
    return None


def _session_for_device(
    ctx: Any,
    device_by_id: str,
    name: str,
    *,
    evidence: dict[str, str] | None = None,
    note_counts: dict[str, int] | None = None,
) -> tuple[dict[str, Any] | None, str | None, str | None]:
    """以穩定 device_by_id 唯一解析 session，再回傳該 session 的 selector。"""
    sessions = ctx.sw.sessions()
    matches = [session for session in sessions if session.get("device_by_id") == device_by_id]
    selector = matches[0].get("com") if len(matches) == 1 else None
    _record_note(
        ctx,
        name,
        json.dumps(
            {"matches": matches, "selector": selector, "sessions": sessions},
            ensure_ascii=False,
            sort_keys=True,
            default=str,
        ),
        evidence=evidence,
        note_counts=note_counts,
    )
    if len(matches) != 1:
        return None, None, f"device_by_id={device_by_id!r} 對應 {len(matches)} 個 session，不能唯一識別 DUT"
    if not isinstance(selector, str) or not selector:
        return None, None, f"DUT session 未提供可用 selector：{matches[0]!r}"
    return matches[0], selector, None


def _manager_snapshot(
    ctx: Any,
    name: str,
    *,
    evidence: dict[str, str] | None = None,
    note_counts: dict[str, int] | None = None,
) -> tuple[tuple[tuple[str, str], ...] | None, float, str | None]:
    """保存完整 device.list（by_id 與 real_path），供比對 manager 是否見到 Delta。"""
    observed_at = time.monotonic()
    response = ctx.sw.run("device", "list", timeout=2.0)
    devices = response.get("devices")
    if response.get("_rc", 0) != 0 or not isinstance(devices, list):
        _record_note(
            ctx,
            name,
            json.dumps(response, ensure_ascii=False, sort_keys=True, default=str),
            evidence=evidence,
            note_counts=note_counts,
        )
        return None, observed_at, f"device.list 無法取得有效快照：{response!r}"
    snapshot: list[tuple[str, str]] = []
    for device in devices:
        by_id = device.get("by_id") if isinstance(device, dict) else None
        real_path = device.get("real_path") if isinstance(device, dict) else None
        if not isinstance(by_id, str) or not isinstance(real_path, str):
            _record_note(
                ctx,
                name,
                json.dumps(response, ensure_ascii=False, sort_keys=True, default=str),
                evidence=evidence,
                note_counts=note_counts,
            )
            return None, observed_at, f"device.list 項目缺少 by_id／real_path：{device!r}"
        snapshot.append((by_id, real_path))
    snapshot.sort()
    _record_note(
        ctx,
        name,
        json.dumps(
            {"observed_at_monotonic": observed_at, "devices": snapshot},
            ensure_ascii=False,
            sort_keys=True,
        ),
        evidence=evidence,
        note_counts=note_counts,
    )
    return tuple(snapshot), observed_at, None


def _is_com_port(path: str, com: str) -> bool:
    normalized = path.strip().replace("/", "\\")
    prefix = "\\\\.\\"
    if normalized.startswith(prefix):
        normalized = normalized[len(prefix) :]
    return normalized.casefold() == com.casefold()


def _result(status: str, reason: str, reason_code: str, *, category: str = "test") -> CaseResult:
    return CaseResult(status, reason=reason, category=category, reason_code=reason_code)


def _run(ctx: Any) -> CaseResult:
    evidence: dict[str, str] = {}
    note_counts: dict[str, int] = {}

    def include_evidence(result: CaseResult) -> CaseResult:
        result.evidence = {**evidence, **result.evidence}
        return result

    if not isinstance(ctx.cfg.get("com0com_control_argv"), list):
        return include_evidence(
            _result(
                "SKIP",
                "testbed 未設定僅操作指定虛擬 COM pair 的 com0com_control_argv",
                "com0com_control_unavailable",
                category="environment",
            )
        )
    manager_before, manager_before_at, snapshot_error = _manager_snapshot(
        ctx,
        "manager-devices-before.json",
        evidence=evidence,
        note_counts=note_counts,
    )
    if snapshot_error or manager_before is None:
        return include_evidence(
            _result(
                "FAIL",
                snapshot_error or "無法保存 manager 裝置清單",
                "manager_snapshot_unavailable",
            )
        )
    target_rows = [entry for entry in manager_before if _is_com_port(entry[1], _DUT_COM)]
    if len(target_rows) != 1:
        return include_evidence(
            _result(
                "SKIP",
                f"manager device.list 中 {_DUT_COM} 裝置出現 {len(target_rows)} 次，不能建立唯一基準",
                "manager_device_identity_unavailable",
                category="environment",
            )
        )
    device_by_id = target_rows[0][0]
    before, selector, identity_error = _session_for_device(
        ctx,
        device_by_id,
        "session-before.json",
        evidence=evidence,
        note_counts=note_counts,
    )
    if identity_error or before is None or selector is None:
        return include_evidence(
            _result(
                "FAIL",
                identity_error or "無法唯一解析 DUT session",
                "device_session_ambiguous",
            )
        )
    if before.get("state") != "READY":
        return include_evidence(
            _result(
                "SKIP",
                f"{selector} 未處於 READY，無法開始 USB 短暫斷線回歸",
                "board_not_ready",
                category="environment",
            )
        )

    # 在送出 disconnect 前就安排冪等 reconnect；helper 即使已切斷 pair 後逾時或回錯，也會進 finally 清理。
    reconnect_needed = True
    result: CaseResult | None = None
    try:
        control_error = _control(ctx, "disconnect", evidence=evidence, note_counts=note_counts)
        if control_error:
            result = _result("FAIL", control_error, "com0com_disconnect_failed", category="environment")
        else:
            deadline = time.monotonic() + 15.0
            failed_session: dict[str, Any] | None = None
            previous_sample_at = manager_before_at
            while time.monotonic() < deadline:
                current, current_selector, identity_error = _session_for_device(
                    ctx,
                    device_by_id,
                    "session-disconnected.json",
                    evidence=evidence,
                    note_counts=note_counts,
                )
                snapshot, snapshot_at, snapshot_error = _manager_snapshot(
                    ctx,
                    "manager-devices-disconnected.json",
                    evidence=evidence,
                    note_counts=note_counts,
                )
                if identity_error or current is None or current_selector != selector:
                    result = _result(
                        "FAIL",
                        identity_error or "NotFound 觀察期間 DUT session selector 改變",
                        "device_session_changed",
                    )
                    break
                if snapshot_error or snapshot is None:
                    result = _result(
                        "FAIL",
                        snapshot_error or "NotFound 觀察期間無法取得 manager 快照",
                        "manager_snapshot_unavailable",
                    )
                    break
                if snapshot_at - previous_sample_at >= _SAMPLE_GAP_LIMIT_S:
                    result = _result(
                        "FAIL",
                        "manager 快照取樣間隔接近或超過 watcher 輪詢週期，不能證明期間沒有 Delta",
                        "manager_snapshot_gap",
                    )
                    break
                previous_sample_at = snapshot_at
                if snapshot != manager_before:
                    result = _result(
                        "SKIP",
                        "manager 裝置清單在 NotFound 前已改變；此輪不屬於相同快照情境",
                        "device_delta_before_not_found",
                        category="environment",
                    )
                    break
                if (
                    current.get("state") == "DETACHED"
                    and current.get("last_error") == _NOT_FOUND
                    and current.get("device_by_id") == device_by_id
                ):
                    failed_session = current
                    break
                time.sleep(0.05)
            else:
                result = _result(
                    "SKIP",
                    f"未觀察到同一 manager 快照下的 DETACHED／last_error={_NOT_FOUND}",
                    "not_found_window_not_observed",
                    category="environment",
                )

            if result is None and failed_session is not None:
                _record_note(
                    ctx,
                    "i300-failure-evidence.json",
                    json.dumps(
                        {
                            "device_by_id": device_by_id,
                            "session_selector": selector,
                            "session": failed_session,
                            "manager_devices": manager_before,
                        },
                        ensure_ascii=False,
                        sort_keys=True,
                        default=str,
                    ),
                    evidence=evidence,
                    note_counts=note_counts,
                )
                control_error = _control(ctx, "reconnect", evidence=evidence, note_counts=note_counts)
                if control_error:
                    result = _result(
                        "FAIL",
                        control_error,
                        "com0com_reconnect_failed",
                        category="environment",
                    )
                else:
                    reconnect_needed = False
                    timeouts = ctx.cfg.get("timeouts") or {}
                    ready_deadline = time.monotonic() + max(
                        180.0, float(timeouts.get("ready_wait_s", 180))
                    )
                    baseline_attempts = int(failed_session.get("reprobe_attempts") or 0)
                    retry_observed = False
                    last_session = failed_session
                    recovery_samples: list[dict[str, Any]] = []
                    while time.monotonic() < ready_deadline:
                        last_session, current_selector, identity_error = _session_for_device(
                            ctx,
                            device_by_id,
                            "session-recovery-sample.json",
                            evidence=evidence,
                            note_counts=note_counts,
                        )
                        snapshot, snapshot_at, snapshot_error = _manager_snapshot(
                            ctx,
                            "manager-devices-recovery-sample.json",
                            evidence=evidence,
                            note_counts=note_counts,
                        )
                        if identity_error or last_session is None or current_selector != selector:
                            result = _result(
                                "FAIL",
                                identity_error or "恢復期間 DUT session selector 改變",
                                "device_session_changed",
                            )
                            break
                        if snapshot_error or snapshot is None:
                            result = _result(
                                "FAIL",
                                snapshot_error or "恢復期間無法取得 manager 快照",
                                "manager_snapshot_unavailable",
                            )
                            break
                        sample_gap = snapshot_at - previous_sample_at
                        if sample_gap >= _SAMPLE_GAP_LIMIT_S:
                            result = _result(
                                "FAIL",
                                "恢復期間 manager 快照取樣間隔超過可證明無 Delta 的範圍",
                                "manager_snapshot_gap",
                            )
                            break
                        previous_sample_at = snapshot_at
                        if snapshot != manager_before:
                            result = _result(
                                "FAIL",
                                "恢復期間 manager 裝置清單／real_path 改變，不能把 READY 歸因於同快照重試",
                                "manager_device_delta_during_recovery",
                            )
                            break
                        attempts = int(last_session.get("reprobe_attempts") or 0)
                        if attempts > baseline_attempts:
                            retry_observed = True
                        recovery_samples.append(
                            {
                                "observed_at_monotonic": snapshot_at,
                                "sample_gap_s": sample_gap,
                                "session_selector": current_selector,
                                "session": last_session,
                                "manager_devices": snapshot,
                            }
                        )
                        if last_session.get("state") == "READY":
                            # READY 會清零 reprobe_attempts；未觀察到計數增加時不得 PASS。
                            if not retry_observed:
                                result = _result(
                                    "FAIL",
                                    "恢復至 READY 前未觀察到自動重試次數增加，不能證明恢復來源",
                                    "automatic_retry_unproven",
                                )
                                break
                            _record_note(
                                ctx,
                                "session-recovery-samples.json",
                                json.dumps(recovery_samples, ensure_ascii=False, sort_keys=True, default=str),
                                evidence=evidence,
                                note_counts=note_counts,
                            )
                            command = ctx.sw.submit_and_wait(
                                selector,
                                "echo I300_USB_REATTACHED",
                                cmd_timeout=float(timeouts.get("cmd_timeout_s", 12)),
                            )
                            _record_note(
                                ctx,
                                "command-after-reattach.json",
                                json.dumps(command, ensure_ascii=False, sort_keys=True, default=str),
                                evidence=evidence,
                                note_counts=note_counts,
                            )
                            if (
                                command.get("status") == "done"
                                and "I300_USB_REATTACHED" in str(command.get("stdout") or "")
                            ):
                                judgment = {
                                    "device_by_id": device_by_id,
                                    "session_selector": selector,
                                    "manager_snapshot": manager_before,
                                    "not_found_session": failed_session,
                                    "retry_attempt_sampled": retry_observed,
                                    "recovery_samples": recovery_samples,
                                    "command": command,
                                }
                                _record_note(
                                    ctx,
                                    "reattach-judgment.json",
                                    json.dumps(judgment, ensure_ascii=False, sort_keys=True, default=str),
                                    evidence=evidence,
                                    note_counts=note_counts,
                                )
                                result = CaseResult(
                                    "PASS",
                                    reason=f'recovery_source: "{_RECOVERY_SOURCE}"',
                                    evidence=dict(evidence),
                                )
                            else:
                                result = _result(
                                    "FAIL",
                                    f"自動接回後 command.submit 未完成：{command!r}",
                                    "command_submit_after_reattach_failed",
                                )
                            break
                        time.sleep(0.05)
                    _record_note(
                        ctx,
                        "session-recovery-samples.json",
                        json.dumps(recovery_samples, ensure_ascii=False, sort_keys=True, default=str),
                        evidence=evidence,
                        note_counts=note_counts,
                    )
                    if result is None:
                        result = _result(
                            "FAIL",
                            "重接 COM pair 後未於 TestPilot 等待上限內恢復 READY；"
                            f"最後狀態={last_session.get('state')!r}，"
                            f"last_error={last_session.get('last_error')!r}",
                            "session_not_ready_after_usb_reattach",
                        )
    finally:
        if reconnect_needed:
            cleanup_error = _control(ctx, "reconnect", evidence=evidence, note_counts=note_counts)
            if cleanup_error:
                result = _result(
                    "FAIL",
                    f"清理時未能恢復 {_DUT_PAIR}：{cleanup_error}",
                    "com0com_cleanup_failed",
                    category="environment",
                )
    return include_evidence(
        result or _result("FAIL", "issue 300 case 未產生判定結果", "missing_case_result")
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
            "僅能在專用測試台執行並持有 bench lease；測試期間不得人工介入。helper 需只中斷／恢復 DUT pair COM20:COM21、保留 console pair COM22:COM23，且 reconnect 必須冪等以供逾時後清理重試。",
            "以 device_by_id 唯一解析 session selector；保存完整 device.list（by_id 與 real_path）及 DETACHED／NotFound 到 READY 的觀測序列。manager 快照改變或取樣中斷超過 watcher 週期時不得 PASS。",
            "READY 會重置 reprobe_attempts；只有觀察到自動重試後才可 PASS，結果標註 recovery_source=unverified-exclusive-bench。WAL 不記錄人工恢復 RPC，無法區分自動重試與人工恢復。未命中 NotFound 視窗會 SKIP，不算 PASS。",
            "硬體與 owner 實跑證據尚未取得，本 case 維持 BLOCKED-OWNER。",
        ),
    )
)
