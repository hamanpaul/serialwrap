"""OD-33 R2(b)：0.3.2 → 新版（driver 的 NEW_VERSION）升級驗證的判定純函式（容器內 driver 與 pytest 共用）。

driver 僅依賴標準函式庫並以系統 python3 執行；profile YAML 解析由 subprocess 呼叫 bundle 或舊版 venv 的 PyYAML。
每個檢查列為 {"id", "verdict": PASS|FAIL|INSUFFICIENT, "reason", "detail"}；整體 verdict 規則見 overall_verdict。
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Iterable

# 每種監管模式都必須產出的檢查（順序即 driver 執行順序）。缺任何一項 → INSUFFICIENT。
REQUIRED_CHECKS: tuple[str, ...] = (
    "old_install_0_3_2",
    "seed_user_data",
    "doctor_green_old",
    "upgrade_with_old_daemon_running",
    "legacy_handoff_direct_setup",
    "upgrade_after_stop",
    "entries_replaced",
    "config_preserved_upgrade",
    "new_daemon_started",
    "supervision_reconciled",
    "state_compatible_upgrade",
    "doctor_green_new",
    "rollback_command",
    "downgrade_manual",
    "config_preserved_downgrade",
    "state_compatible_downgrade",
    "doctor_green_downgrade",
    "reupgrade",
    "no_two_reader",
)

# OD-48 SPEC-GAP #10：systemd-system 只驗「0.3.2 daemon 執行中直接 setup」成功路徑（rollback、手動降級與重新升級
# 屬完整流程，只在 systemd-user／on-demand 跑），必要檢查為完整集合的子集。
REQUIRED_CHECKS_SYSTEMD_SYSTEM: tuple[str, ...] = (
    "old_install_0_3_2",
    "seed_user_data",
    "doctor_green_old",
    "upgrade_with_old_daemon_running",
    "legacy_handoff_direct_setup",
    "upgrade_after_stop",
    "entries_replaced",
    "config_preserved_upgrade",
    "new_daemon_started",
    "supervision_reconciled",
    "state_compatible_upgrade",
    "doctor_green_new",
    "no_two_reader",
)

# OD-50 install.sh 情境（`run-upgrade.sh --scenario install-sh`）：0.3.2 pipx 已安裝且 daemon 已停止 →
# `install.sh --bundle <新版 release 候選 tarball>`。與上列升級情境的必要集合分開判定，不改其語意；
# 與升級情境同名者沿用同一判定（同 driver phase）。「舊 daemon 執行中直接 setup」由升級情境的
# legacy_handoff_direct_setup（OD-48）驗證。
REQUIRED_INSTALL_SH_CHECKS: tuple[str, ...] = (
    "old_install_0_3_2",
    "seed_user_data",
    "doctor_green_old",
    "old_daemon_stopped",
    "install_sh_upgrade",
    "entries_replaced",
    "config_preserved_upgrade",
    "new_daemon_started",
    "supervision_reconciled",
    "state_compatible_upgrade",
    "doctor_green_new",
    "no_two_reader",
)

# attached-legacy 情境：0.3.x daemon 執行中且 attach 一個裝置（plan.attached_paths 非空）、同 uid 另有
# `systemd --user` 與 `(sd-pam)`（fd 目錄不可讀）時，0.4.x 的 `setup` 仍須成功切換，不得等滿逾時。
REQUIRED_ATTACHED_LEGACY_CHECKS: tuple[str, ...] = (
    "old_install_0_3_2",
    "attached_session_ready",
    "user_session_processes",
    "holder_scan_permission",
    "attached_legacy_setup",
)
# 修正後的 setup 應在數十秒內完成；現行 bug 會等滿 330 秒才回 TIMEOUT。
ATTACHED_LEGACY_MAX_SETUP_S = 120.0


def bundle_is_retired(manifest: Any) -> bool:
    """manifest 是否為不含 Python daemon 的安裝包；條件與 install.sh 的 `bundle_is_retired` 相同，不完整一律視為含 runtime。"""
    if not isinstance(manifest, dict) or "dev_build" in manifest:
        return False
    daemon = (manifest.get("components") or {}).get("daemon") or {}
    return manifest.get("stage") == "3" and manifest.get("retirement") == {"python_daemon": "removed"} \
        and isinstance(daemon.get("state_schema"), str)


# 含 Python daemon 的 bundle：install.sh 只提示、不得自動移除舊 pipx 安裝。
PIPX_UNINSTALL_HINT = "pipx uninstall serialwrap"
# 不含 Python daemon 的 bundle：install.sh 自動移除舊 pipx 安裝並印出這一行。
PIPX_REMOVED_NOTE = "legacy pipx install removed"

# 容器內沒有序列硬體（OD-15／OD-16 禁止把真實裝置帶進容器），doctor 的 devices advisory 必然為 0。
# `profile_template_fields` 只在明確的 profile policy（固定情境資料）驗證，不能整類豁免；一般 advisory
# allowlist 仍維持只有 devices，避免把未受控的 drift 視為正常。
ALLOWED_ADVISORY_FAILURES = frozenset({"devices"})

_DAEMON_NAMES = frozenset({"serialwrapd", "serialwrapd.exe", "serialwrapd.py"})
PROFILE_EXPECTATIONS_PATH = Path(__file__).with_name("upgrade_profile_expectations.json")
_PROFILE_POLICY_PHASES = frozenset({
    "before_asset_addition",
    "asset_added_not_migrated",
    "migrated",
    "materialized",
})
_PROFILE_UNSUPPORTED_MODES = frozenset({"legacy_0_3_2", "downgrade"})

# 升級前寫入的使用者資料（driver phase_seed 建立）：基線必須真的含這些，相容比對才不會空轉。
SEED_ALIASES = frozenset({"upgbench", "pinned"})
SEED_BINDINGS = {"shellboard:COM7": "/dev/serial/by-id/usb-UPGRADE_REBOUND-if00-port0"}
SEED_CONFIG_FILES = frozenset({"profiles/bench.yaml"})

# 規格上預期的拒絕原因（release-0.4.0-plan.md §6）：現場未改動之外，拒絕原因也必須相符。
# OD-48 起只用於「非 legacy 的不支援交接」daemon；0.3.x daemon 必須改走舊版停止路徑，拒絕即 FAIL。
REFUSAL_LEGACY_HANDOFF = {"error_code": "METHOD_NOT_FOUND", "probe": "daemon.handoff_stop"}
LEGACY_STOP_METHODS = frozenset({"systemctl_stop", "rpc_daemon_stop"})
REFUSAL_ROLLBACK_UNAVAILABLE = {"error_code": "INVALID_ARGS", "reason": "rollback_unavailable"}


def row(check_id: str, verdict: str, reason: str | None = None, **detail: Any) -> dict[str, Any]:
    return {"id": check_id, "verdict": verdict, "reason": reason, "detail": detail}


def is_daemon_argv(argv: list[str]) -> bool:
    """argv 是否為 serialwrapd 行程本身（launcher、python 直譯器執行 serialwrapd(.py) 或 -m sw_core.daemon）。

    只看 argv[0] 與直譯器的第一個非選項參數；shell、runuser、grep 等命令字串中出現 serialwrapd 不算。
    """
    if not argv:
        return False
    base0 = os.path.basename(argv[0])
    if base0 in _DAEMON_NAMES:
        return True
    if not base0.startswith("python"):
        return False
    args = iter(argv[1:])
    for arg in args:
        if arg == "-m":
            return next(args, "") == "sw_core.daemon"
        if arg in ("-c", "-"):
            return False
        if arg.startswith("-"):
            continue
        return os.path.basename(arg) in _DAEMON_NAMES
    return False


def _read_argv(pid_dir: Path) -> list[str] | None:
    try:
        raw = (pid_dir / "cmdline").read_bytes()
    except OSError:
        return None
    return [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]


def _read_ppid(pid_dir: Path) -> int | None:
    try:
        text = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    # comm 以括號包住且可能含空白：取最後一個 ')' 之後的欄位
    fields = text[text.rfind(")") + 1:].split()
    try:
        return int(fields[1])
    except (IndexError, ValueError):
        return None


def _read_stat_fields(pid_dir: Path) -> list[str] | None:
    """/proc/<pid>/stat 在 comm 之後的欄位（[0] 為 state、[19] 為啟動時間 starttime）。"""
    try:
        text = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    return text[text.rfind(")") + 1:].split()


def _start_ticks(pid_dir: Path) -> str | None:
    fields = _read_stat_fields(pid_dir)
    return fields[19] if fields and len(fields) > 19 else None


def daemon_process_tree(proc_root: Path = Path("/proc")) -> dict[int, str | None]:
    """所有 serialwrapd 行程（含 launcher 與其 python 子行程）及其子孫的 PID → 啟動時間（PID 重用以此辨識）。"""
    try:
        entries = [e for e in proc_root.iterdir() if e.name.isdigit()]
    except OSError:
        return {}
    parents: dict[int, int | None] = {}
    tree: set[int] = set()
    for entry in entries:
        pid = int(entry.name)
        parents[pid] = _read_ppid(entry)
        argv = _read_argv(entry)
        if argv and is_daemon_argv(argv):
            tree.add(pid)
    grown = True
    while grown:
        grown = False
        for pid, ppid in parents.items():
            if pid not in tree and ppid in tree:
                tree.add(pid)
                grown = True
    return {pid: _start_ticks(proc_root / str(pid)) for pid in sorted(tree)}


def daemon_socket_paths(pids: Iterable[int], config_text: str, *, proc_root: Path = Path("/proc")) -> list[str]:
    """daemon 綁定的 unix socket：各行程 argv 的 `--socket`，加上 config.yaml 的 `socket_path`（daemon 啟動後寫入的
    有效 endpoint；0.3.2 pipx 入口以預設 endpoint 起時 argv 沒有 --socket）。tcp:// 等非路徑值略過。"""
    found: set[str] = set()
    for pid in pids:
        argv = _read_argv(proc_root / str(pid)) or []
        for i, arg in enumerate(argv):
            if arg == "--socket" and i + 1 < len(argv):
                found.add(argv[i + 1])
            elif arg.startswith("--socket="):
                found.add(arg.split("=", 1)[1])
    for line in config_text.splitlines():
        key, sep, value = line.partition(":")
        if sep and key.strip() == "socket_path":
            found.add(value.split("#", 1)[0].strip().strip("'\""))
    return sorted(path for path in found if path.startswith("/"))


def wait_daemon_gone(before: dict[int, str | None], sockets: Iterable[str], *, timeout: float, interval: float = 0.1,
                     proc_root: Path = Path("/proc")) -> dict[str, Any]:
    """`daemon stop` 之後的有界等待（Docker on-demand 預熱競態裁決）：`before`（停止前的 daemon_process_tree）中每個
    行程都已結束（同 PID 但啟動時間不同視為已結束、zombie 已釋放資源亦然）、沒有任何 serialwrapd 實例、且 `sockets`
    的 socket 檔都已移除，才回 gone=True。逾時回 gone=False 並列出殘留項，由呼叫端判 FAIL 並記錄。"""
    sockets = sorted(set(sockets))
    t0 = time.monotonic()
    deadline = t0 + timeout
    while True:
        alive = []
        for pid, ticks in sorted(before.items()):
            fields = _read_stat_fields(proc_root / str(pid))
            if fields and fields[0] != "Z" and (ticks is None or len(fields) <= 19 or fields[19] == ticks):
                alive.append(pid)
        instances = scan_daemon_instances(proc_root)
        left = [path for path in sockets if os.path.lexists(path)]
        gone = not alive and not instances and not left
        if gone or time.monotonic() >= deadline:
            detail: dict[str, Any] = {"gone": gone, "waited_ms": int((time.monotonic() - t0) * 1000),
                                      "timeout_s": timeout, "pids": sorted(before), "sockets": sockets}
            if not gone:
                detail.update(alive=alive, instances=instances, sockets_left=left)
            return detail
        time.sleep(interval)


def scan_daemon_instances(proc_root: Path = Path("/proc")) -> list[int]:
    """回傳 daemon 實例的 PID（排序）。祖先鏈上另有 daemon 行程者（launcher 的子行程）併入祖先，不另計。"""
    daemons: dict[int, int | None] = {}
    try:
        entries = list(proc_root.iterdir())
    except OSError:
        return []
    for entry in entries:
        if not entry.name.isdigit():
            continue
        argv = _read_argv(entry)
        if argv and is_daemon_argv(argv):
            daemons[int(entry.name)] = _read_ppid(entry)
    roots = []
    for pid in daemons:
        seen = set()
        parent = daemons.get(pid)
        nested = False
        while parent and parent not in seen and parent != pid:
            if parent in daemons:
                nested = True
                break
            seen.add(parent)
            parent = _read_ppid(proc_root / str(parent))
        if not nested:
            roots.append(pid)
    return sorted(roots)


def judge_two_reader(samples: Iterable[tuple[float, list[int]]], *, min_samples: int) -> dict[str, Any]:
    """任何取樣同時有兩個以上 daemon 實例 → FAIL；取樣數不足 → INSUFFICIENT。"""
    samples = list(samples)
    overlaps = [{"t": t, "pids": sorted(pids)} for t, pids in samples if len(pids) > 1]
    seen: list[int] = []
    for _, pids in samples:
        for pid in pids:
            if pid not in seen:
                seen.append(pid)
    detail = {"samples": len(samples), "overlaps": overlaps[:20], "overlap_count": len(overlaps),
              "instances_seen": seen}
    if overlaps:
        return row("no_two_reader", "FAIL", "同一時間出現兩個以上 serialwrapd 實例（two-reader）", **detail)
    if len(samples) < min_samples:
        return row("no_two_reader", "INSUFFICIENT", f"取樣數 {len(samples)} < {min_samples}", **detail)
    return row("no_two_reader", "PASS", None, **detail)


def snapshot_files(root: Path) -> dict[str, str]:
    """root 下所有一般檔案的相對路徑 → sha256（不跟隨 symlink 目錄）。"""
    result: dict[str, str] = {}
    if not root.is_dir():
        return result
    for path in sorted(root.rglob("*")):
        if path.is_file() and not path.is_symlink():
            result[path.relative_to(root).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return result


def snapshot_file_bytes(root: Path) -> dict[str, bytes]:
    """與 snapshot_files 使用同一檔案集合，保留逐位元組升級證據。"""
    result: dict[str, bytes] = {}
    if not root.is_dir():
        return result
    for path in sorted(root.rglob("*")):
        if path.is_file() and not path.is_symlink():
            result[path.relative_to(root).as_posix()] = path.read_bytes()
    return result


def judge_files_preserved(check_id: str, before: dict[str, str], after: dict[str, str],
                          expected_overwrites: dict[str, str] | None = None) -> dict[str, Any]:
    """既有檔案逐位元組保留。`expected_overwrites`（路徑 → 新 bundle 權威內容的 sha256）列出 setup 依 0.3.2 同語意
    覆寫的套件管理檔：只允許變成該權威內容；遺失或其他內容一律 FAIL（S1-f3c66b4-1）。"""
    expected = expected_overwrites or {}
    missing = sorted(set(before) - set(after))
    package_updated = sorted(k for k in before if k in after and before[k] != after[k] and expected.get(k) == after[k])
    changed = sorted(k for k in before if k in after and before[k] != after[k] and k not in package_updated)
    added = sorted(set(after) - set(before))
    if missing or changed:
        return row(check_id, "FAIL", "既有設定或 profile 遺失／被改寫", missing=missing, changed=changed, added=added,
                   package_updated=package_updated)
    return row(check_id, "PASS", None, files=len(before), added=added, package_updated=package_updated)


_P290_YAML_PROBE = r"""
import copy
import json
import sys

try:
    import yaml
except ModuleNotFoundError as exc:
    if exc.name == "yaml":
        print(json.dumps({"status": "missing_pyyaml"}))
        raise SystemExit(0)
    raise

def truthy(value):
    return bool(value)

def py_string(value):
    if isinstance(value, bool):
        return "True" if value else "False"
    return str(value)

def eligible(profile):
    if not isinstance(profile, dict) or "timeout_recovery_keys" in profile:
        return False
    platform = profile.get("platform")
    return truthy(platform) and py_string(platform).strip().lower() == "prpl"

def candidates(document):
    if not isinstance(document, dict):
        return []
    found = []
    recognized = 0
    profiles = document.get("profiles")
    if isinstance(profiles, dict):
        for name, profile in profiles.items():
            if not isinstance(profile, dict):
                continue
            if not py_string(name).strip():
                continue
            recognized += 1
            if eligible(profile):
                found.append(profile)
    elif isinstance(profiles, list):
        for profile in profiles:
            if not isinstance(profile, dict):
                continue
            name = profile.get("name")
            if not truthy(name):
                name = profile.get("profile_name")
            if not truthy(name) or not py_string(name).strip():
                continue
            recognized += 1
            if eligible(profile):
                found.append(profile)
    if recognized == 0 and eligible(document):
        found.append(document)
    return found

try:
    pair = json.load(sys.stdin)
    before = yaml.safe_load(pair["before"])
    after = yaml.safe_load(pair["after"])
    expected = copy.deepcopy(before)
    targets = candidates(expected)
    for profile in targets:
        profile["timeout_recovery_keys"] = ["CTRL_C"]
except (UnicodeError, yaml.YAMLError, TypeError, ValueError, KeyError) as exc:
    result = {"status": "invalid_yaml", "error_type": type(exc).__name__}
else:
    result = {"status": "ok", "candidate_count": len(targets), "semantic_match": expected == after,
              "pyyaml_version": getattr(yaml, "__version__", None)}
print(json.dumps(result, ensure_ascii=False, sort_keys=True))
"""


def _p290_yaml_migration_probe(before: bytes, after: bytes, *,
                               candidate_python: str | Path | None,
                               fallback_python: str | Path | None) -> dict[str, Any]:
    """用候選 runtime／舊版 venv 的 PyYAML 確認只改到缺欄位的 prpl templates。"""
    try:
        before_text = before.decode("utf-8")
        after_text = after.decode("utf-8")
    except UnicodeDecodeError:
        return {"status": "invalid_utf8"}
    interpreters: list[str] = []
    for value in (candidate_python, fallback_python, sys.executable):
        if value is not None and str(value) not in interpreters:
            interpreters.append(str(value))
    # JSON 在 pipe 上只使用 ASCII，避免 Windows 非 UTF-8 stdin locale 破壞 YAML Unicode 內容。
    payload = json.dumps({"before": before_text, "after": after_text}, ensure_ascii=True).encode("ascii")
    attempts: list[dict[str, Any]] = []
    for interpreter in interpreters:
        try:
            process = subprocess.run(
                [interpreter, "-I", "-c", _P290_YAML_PROBE],
                input=payload, capture_output=True, timeout=15, check=False,
            )
        except subprocess.TimeoutExpired:
            return {"status": "parser_timeout", "attempts": attempts}
        except OSError as exc:
            attempts.append({"interpreter": interpreter, "status": type(exc).__name__})
            continue
        if process.returncode != 0:
            return {"status": "parser_failed", "returncode": process.returncode, "attempts": attempts}
        try:
            result = json.loads(process.stdout)
        except (UnicodeDecodeError, json.JSONDecodeError):
            return {"status": "parser_invalid_output", "attempts": attempts}
        if type(result) is not dict or type(result.get("status")) is not str:
            return {"status": "parser_invalid_result", "attempts": attempts}
        attempts.append({"interpreter": interpreter, "status": result["status"],
                         "pyyaml_version": result.get("pyyaml_version")})
        if result["status"] == "missing_pyyaml":
            continue
        result["attempts"] = attempts
        return result
    return {"status": "parser_unavailable", "attempts": attempts}


def _p290_only_inserted_fields(before: bytes, after: bytes, count: int) -> bool:
    """確認差異只有 count 行精確的 timeout_recovery_keys 插入，允許 EOF 所需的一個換行。"""
    if count <= 0:
        return False
    bases = [before]
    if before and not before.endswith(b"\n"):
        newline = b"\r\n" if b"\r\n" in before else b"\n"
        bases.append(before + newline)
    after_lines = after.splitlines(keepends=True)
    field_line = re.compile(rb" *timeout_recovery_keys: \[CTRL_C\](?:\r?\n)?\Z")

    for base in bases:
        before_lines = base.splitlines(keepends=True)
        i = j = removed = 0
        while i < len(after_lines):
            line = after_lines[i]
            if j < len(before_lines) and line == before_lines[j]:
                i += 1
                j += 1
                continue
            if removed < count and field_line.fullmatch(line):
                i += 1
                removed += 1
                continue
            break
        if i == len(after_lines) and j == len(before_lines) and removed == count:
            return True
    return False


def _p290_is_system_profile_path(path: str) -> bool:
    """判定 system profile snapshot 路徑；這些檔案不得走 expected_overwrites 整檔豁免。"""
    normalized = "/" + path.replace("\\", "/").lstrip("/")
    return "/etc/serialwrap/profiles/" in normalized and normalized.endswith((".yaml", ".yml"))


def judge_files_preserved_with_p290_migration(
    check_id: str,
    before: dict[str, str],
    after: dict[str, str],
    *,
    before_bytes: dict[str, bytes],
    after_bytes: dict[str, bytes],
    expected_overwrites: dict[str, str] | None = None,
    candidate_python: str | Path | None = None,
    fallback_python: str | Path | None = None,
) -> dict[str, Any]:
    """保留原有 hash 判準，只額外允許 OD-33 核准的 prpl 欄位精確遷移。"""
    expected = expected_overwrites or {}
    missing = sorted(set(before) - set(after))
    package_updated = sorted(
        k for k in before
        if k in after and before[k] != after[k] and expected.get(k) == after[k]
        and not _p290_is_system_profile_path(k)
    )
    changed = sorted(k for k in before if k in after and before[k] != after[k] and k not in package_updated)
    added = sorted(set(after) - set(before))
    migrated: list[str] = []
    rejected: dict[str, str] = {}
    for path in changed:
        if path in expected and not _p290_is_system_profile_path(path):
            rejected[path] = "managed profile did not match the expected package asset"
            continue
        old = before_bytes.get(path)
        new = after_bytes.get(path)
        if old is None or new is None:
            rejected[path] = "migration bytes unavailable"
            continue
        if hashlib.sha256(old).hexdigest() != before[path] or hashlib.sha256(new).hexdigest() != after[path]:
            rejected[path] = "migration bytes do not match recorded hashes"
            continue
        probe = _p290_yaml_migration_probe(
            old, new, candidate_python=candidate_python, fallback_python=fallback_python,
        )
        count = probe.get("candidate_count") if probe.get("status") == "ok" else 0
        if probe.get("status") != "ok" or type(count) is not int or count < 1:
            rejected[path] = f"migration YAML could not be validated: {probe.get('status')}"
            continue
        if probe.get("semantic_match") is not True:
            rejected[path] = "migration changed YAML semantics beyond the approved key"
            continue
        if not _p290_only_inserted_fields(old, new, count):
            rejected[path] = "migration bytes contain changes beyond exact key insertion"
            continue
        migrated.append(path)

    unapproved_changes = sorted(set(changed) - set(migrated))
    detail = {
        "files": len(before),
        "missing": missing,
        "changed": unapproved_changes,
        "added": added,
        "package_updated": package_updated,
        "p290_migrated": sorted(migrated),
        "p290_rejected": rejected,
    }
    if missing or unapproved_changes:
        return row(check_id, "FAIL", "既有設定或 profile 遺失／被改寫", **detail)
    return row(check_id, "PASS", None, **detail)


def _alias_key(entry: dict[str, Any]) -> tuple[str, str, str, str]:
    return (str(entry.get("alias")), str(entry.get("session_id") or ""), str(entry.get("device_by_id") or ""),
            str(entry.get("profile") or ""))


def judge_state_compatible(base: dict[str, Any], now: dict[str, Any], check_id: str = "state_compatible") -> dict[str, Any]:
    """alias（名稱、session_id、by-id、profile；不含時間戳）與 session 的 by-id 綁定須與基線相同。"""
    base_aliases = {_alias_key(a) for a in base.get("aliases") or []}
    now_aliases = {_alias_key(a) for a in now.get("aliases") or []}
    base_bind = {s.get("session_id"): s.get("device_by_id") for s in base.get("sessions") or []}
    now_bind = {s.get("session_id"): s.get("device_by_id") for s in now.get("sessions") or []}
    aliases_missing = sorted(base_aliases - now_aliases)
    bindings_changed = sorted(str(sid) for sid, dev in base_bind.items() if now_bind.get(sid) != dev)
    detail = {"aliases_missing": [list(a) for a in aliases_missing], "bindings_changed": bindings_changed,
              "aliases_added": [list(a) for a in sorted(now_aliases - base_aliases)]}
    if aliases_missing or bindings_changed:
        return row(check_id, "FAIL", "alias 或 binding 與升級前不一致", **detail)
    return row(check_id, "PASS", None, **detail)


def _canonicalize_field_list(values: Any, *, label: str) -> list[str]:
    if type(values) is not list:
        raise ValueError(f"{label} 必須為 list[str]")
    if any(type(item) is not str or not item for item in values):
        raise ValueError(f"{label} 必須只含非空字串")
    if len(values) != len(set(values)):
        raise ValueError(f"{label} 含重複項目")
    return sorted(values)


def _validate_profile_expectation_entry(name: str, entry: Any, *, supported: bool) -> None:
    if type(entry) is not dict:
        raise ValueError(f"profile expectation {name} 必須為 object")
    if entry.get("phase") != name or type(entry.get("supported")) is not bool:
        raise ValueError(f"profile expectation {name} 的 phase/supported 無效")
    if entry["supported"] is not supported:
        raise ValueError(f"profile expectation {name} 的 supported 不符政策類別")
    common = _canonicalize_field_list(entry.get("expected_common_templates"),
                                      label=f"{name}.expected_common_templates")
    missing = entry.get("expected_missing_fields")
    if type(missing) is not dict or any(type(key) is not str for key in missing):
        raise ValueError(f"{name}.expected_missing_fields 必須為 object[str, list[str]]")
    normalized_missing = {
        template: _canonicalize_field_list(fields, label=f"{name}.expected_missing_fields[{template!r}]")
        for template, fields in missing.items()
    }
    if not set(normalized_missing) <= set(common) or any(not fields for fields in normalized_missing.values()):
        raise ValueError(f"{name}.expected_missing_fields 只能列出有缺漏的共同 template")
    _canonicalize_field_list(entry.get("allowed_migration_fields"), label=f"{name}.allowed_migration_fields")
    if supported:
        if not common or type(entry.get("target_asset_revision")) is not str:
            raise ValueError(f"{name} 支援的政策必須指定共同 template 與資產 revision")
    else:
        if common or normalized_missing or entry["allowed_migration_fields"]:
            raise ValueError(f"{name} 不支援模式不得含比較或遷移預期")
        if type(entry.get("unsupported_reason")) is not str or not entry["unsupported_reason"]:
            raise ValueError(f"{name} 不支援模式必須說明原因")


def load_profile_expectations(path: str | Path | None = None) -> dict[str, Any]:
    """讀取並驗證受版控的 OD-33 固定情境，不從 doctor 輸出推導政策。"""
    policy_path = PROFILE_EXPECTATIONS_PATH if path is None else Path(path)
    try:
        document = json.loads(policy_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"無法讀取 profile expectation policy: {type(exc).__name__}") from exc
    if type(document) is not dict or type(document.get("schema_version")) is not int or document["schema_version"] != 1:
        raise ValueError("profile expectation schema_version 無效")
    if type(document.get("policy_id")) is not str or not document["policy_id"]:
        raise ValueError("profile expectation policy_id 無效")
    source = document.get("source")
    source_fields = ("fixture_id", "fixture_kind", "source_version", "source_ref", "source_path", "source_sha256")
    if type(source) is not dict or any(type(source.get(key)) is not str or not source[key] for key in source_fields):
        raise ValueError("profile expectation source provenance 不完整")
    if source["fixture_kind"] != "tagged_release_asset" or len(source["source_sha256"]) != 64 \
            or any(char not in "0123456789abcdef" for char in source["source_sha256"]):
        raise ValueError("profile expectation source 必須指向可追溯的 tagged release asset")
    target = document.get("target_asset")
    target_fields = ("asset_id", "asset_path", "migration_policy_id")
    if type(target) is not dict or any(type(target.get(key)) is not str or not target[key] for key in target_fields):
        raise ValueError("profile expectation target_asset 不完整")
    phases = document.get("phases")
    unsupported_modes = document.get("unsupported_modes")
    if type(phases) is not dict or set(phases) != _PROFILE_POLICY_PHASES:
        raise ValueError("profile expectation phases 必須精確列出四個核准階段")
    if type(unsupported_modes) is not dict or set(unsupported_modes) != _PROFILE_UNSUPPORTED_MODES:
        raise ValueError("profile expectation unsupported_modes 必須明列舊版與降級")
    for name, entry in phases.items():
        _validate_profile_expectation_entry(name, entry, supported=True)
    for name, entry in unsupported_modes.items():
        _validate_profile_expectation_entry(name, entry, supported=False)
    return document


def select_profile_policy(phase: str) -> dict[str, Any]:
    """依呼叫端明確提供的階段選出政策；未知階段不會退回較寬鬆預設值。"""
    if type(phase) is not str:
        raise ValueError("profile policy phase 必須為字串")
    document = load_profile_expectations()
    entry = document["phases"].get(phase)
    if entry is None:
        entry = document["unsupported_modes"].get(phase)
    if entry is None:
        raise ValueError(f"沒有登錄 profile policy phase: {phase}")
    selected = dict(entry)
    selected["policy_id"] = document["policy_id"]
    selected["source"] = dict(document["source"])
    selected["target_asset"] = dict(document["target_asset"])
    selected["migration_policy_id"] = document["target_asset"]["migration_policy_id"]
    return selected


_PROFILE_YAML_PROBE = r"""
import json
import sys

try:
    import yaml
except ModuleNotFoundError as exc:
    if exc.name == "yaml":
        print(json.dumps({"status": "missing_pyyaml"}))
        raise SystemExit(0)
    raise

path, template_name, expected_platform, field_name = sys.argv[1:]
try:
    with open(path, encoding="utf-8") as stream:
        document = yaml.safe_load(stream)
except (OSError, UnicodeError, yaml.YAMLError) as exc:
    result = {"status": "invalid_yaml", "error_type": type(exc).__name__}
else:
    if not isinstance(document, dict):
        result = {"status": "not_mapping"}
    elif not isinstance(document.get("profiles"), dict):
        result = {"status": "profiles_not_mapping"}
    elif template_name not in document["profiles"]:
        result = {"status": "template_missing"}
    elif not isinstance(document["profiles"][template_name], dict):
        result = {"status": "template_not_mapping"}
    else:
        profile = document["profiles"][template_name]
        if profile.get("platform") != expected_platform:
            result = {"status": "platform_mismatch"}
        elif field_name not in profile:
            result = {"status": "field_missing"}
        else:
            result = {"status": "ok", "has_field": True}
result["pyyaml_version"] = getattr(yaml, "__version__", None)
print(json.dumps(result, ensure_ascii=False, sort_keys=True))
"""


def _profile_template_field_probe(path: str | Path, *, template: str, platform: str, field: str,
                                  candidate_python: str | Path | None,
                                  fallback_python: str | Path | None) -> dict[str, Any]:
    """以候選 bundle 或舊版 venv 的 PyYAML 解析 profile，不依賴容器系統套件。"""
    attempts: list[dict[str, Any]] = []
    selected: dict[str, Any] | None = None
    selected_path: str | None = None

    for python_path in (candidate_python, fallback_python):
        if python_path is None:
            continue
        interpreter = str(python_path)
        try:
            process = subprocess.run(
                [interpreter, "-I", "-c", _PROFILE_YAML_PROBE,
                 str(path), template, platform, field],
                capture_output=True, text=True, timeout=15, check=False,
            )
        except subprocess.TimeoutExpired:
            attempts.append({"interpreter_path": interpreter, "status": "timeout"})
            return {"has_field": False, "error": "YAML parser subprocess timed out",
                    "evidence": {"interpreter_path": interpreter, "pyyaml_version": None,
                                 "parser_attempts": attempts}}
        except UnicodeError as exc:
            attempts.append({"interpreter_path": interpreter, "status": "invalid_parser_output",
                             "error_type": type(exc).__name__})
            return {"has_field": False, "error": "YAML parser returned invalid output",
                    "evidence": {"interpreter_path": interpreter, "pyyaml_version": None,
                                 "parser_attempts": attempts}}
        except OSError as exc:
            attempts.append({"interpreter_path": interpreter, "status": "unavailable",
                             "error_type": type(exc).__name__})
            continue

        if process.returncode != 0:
            attempts.append({"interpreter_path": interpreter, "status": "parser_exit",
                             "returncode": process.returncode})
            return {"has_field": False, "error": "YAML parser subprocess failed",
                    "evidence": {"interpreter_path": interpreter, "pyyaml_version": None,
                                 "parser_attempts": attempts}}
        try:
            result = json.loads(process.stdout)
        except (TypeError, json.JSONDecodeError):
            attempts.append({"interpreter_path": interpreter, "status": "invalid_parser_output"})
            return {"has_field": False, "error": "YAML parser returned invalid output",
                    "evidence": {"interpreter_path": interpreter, "pyyaml_version": None,
                                 "parser_attempts": attempts}}
        if type(result) is not dict or type(result.get("status")) is not str:
            attempts.append({"interpreter_path": interpreter, "status": "invalid_parser_result"})
            return {"has_field": False, "error": "YAML parser returned an invalid result",
                    "evidence": {"interpreter_path": interpreter, "pyyaml_version": None,
                                 "parser_attempts": attempts}}

        attempts.append({"interpreter_path": interpreter, "status": result["status"],
                         "pyyaml_version": result.get("pyyaml_version")})
        if result["status"] == "missing_pyyaml":
            continue
        selected = result
        selected_path = interpreter
        break

    evidence = {"interpreter_path": selected_path,
                "pyyaml_version": selected.get("pyyaml_version") if selected else None,
                "parser_attempts": attempts}
    if selected is None:
        return {"has_field": False, "error": "PyYAML parser unavailable", "evidence": evidence}

    status = selected["status"]
    if status == "ok":
        return {"has_field": selected.get("has_field") is True, "error": None, "evidence": evidence}
    errors = {
        "invalid_yaml": "YAML parse failed: " + str(selected.get("error_type", "unknown")),
        "not_mapping": "YAML document is not a mapping",
        "profiles_not_mapping": "profiles is not a mapping",
        "template_missing": f"template {template!r} is missing",
        "template_not_mapping": f"template {template!r} is not a mapping",
        "platform_mismatch": f"template {template!r} is not platform {platform!r}",
        "field_missing": f"template {template!r} lacks field {field!r}",
    }
    return {"has_field": False, "error": errors.get(status, "YAML parser returned an unsupported result"),
            "evidence": evidence}


def judge_p290_profile_migration(check_id: str, target_asset_path: str | Path, live_profile_path: str | Path,
                                 *, migration_policy_id: str,
                                 candidate_python: str | Path | None = None,
                                 fallback_python: str | Path | None = None) -> dict[str, Any]:
    """升級完成必須同時含 p290 欄位於候選資產與實際管理目錄。"""
    field = "timeout_recovery_keys"
    template = "prpl-template"
    platform = "prpl"
    if migration_policy_id != "p290-template-migration-v1":
        return row(check_id, "FAIL", "不支援的 profile migration policy",
                   migration_policy_id=migration_policy_id)
    target = _profile_template_field_probe(
        target_asset_path, template=template, platform=platform, field=field,
        candidate_python=candidate_python, fallback_python=fallback_python,
    )
    live = _profile_template_field_probe(
        live_profile_path, template=template, platform=platform, field=field,
        candidate_python=candidate_python, fallback_python=fallback_python,
    )
    missing = []
    if not target["has_field"]:
        missing.append("target_asset")
    if not live["has_field"]:
        missing.append("live_profile")
    verdict = "FAIL" if missing else "PASS"
    reason = "p290 timeout_recovery_keys 缺於 " + ", ".join(missing) if missing else None
    return row(check_id, verdict, reason,
               migration_policy_id=migration_policy_id, template=template, platform=platform, field=field,
               target_asset_path=str(target_asset_path), target_asset_has_field=target["has_field"],
               target_asset_error=target["error"], target_asset_yaml=target["evidence"],
               live_profile_path=str(live_profile_path), live_profile_has_field=live["has_field"],
               live_profile_error=live["error"], live_profile_yaml=live["evidence"])


def _validate_profile_policy(profile_policy: Any) -> tuple[bool, list[str], dict[str, list[str]]]:
    if type(profile_policy) is not dict:
        raise ValueError("profile_policy 必須由 select_profile_policy() 明確選出")
    if type(profile_policy.get("supported")) is not bool:
        raise ValueError("profile_policy.supported 必須為真 boolean")
    phase = profile_policy.get("phase")
    if type(phase) is not str:
        raise ValueError("profile_policy.phase 必須為字串")
    expected_policy = select_profile_policy(phase)
    if profile_policy != expected_policy:
        raise ValueError("profile_policy 與受版控政策不一致")
    supported = profile_policy["supported"]
    common = _canonicalize_field_list(profile_policy["expected_common_templates"],
                                      label="expected_common_templates")
    missing = profile_policy["expected_missing_fields"]
    if type(missing) is not dict or any(type(template) is not str for template in missing):
        raise ValueError("expected_missing_fields 必須為 object[str, list[str]]")
    normalized_missing = {
        template: _canonicalize_field_list(fields, label=f"expected_missing_fields[{template!r}]")
        for template, fields in missing.items()
    }
    if not set(normalized_missing) <= set(common) or any(not fields for fields in normalized_missing.values()):
        raise ValueError("expected_missing_fields 只能列出有缺漏的共同 template")
    _canonicalize_field_list(profile_policy["allowed_migration_fields"], label="allowed_migration_fields")
    return supported, common, normalized_missing


def _profile_check_payload_error(profile_check: dict[str, Any], *, expected_common: list[str],
                                 expected_missing: dict[str, list[str]]) -> str | None:
    required = ("comparison_status", "missing_fields", "compared_templates", "reason")
    if any(key not in profile_check for key in required):
        return "profile_template_fields payload 缺必要欄位"
    status = profile_check["comparison_status"]
    if type(status) is not str:
        return "profile_template_fields.comparison_status 必須為字串"
    if status not in {"matched", "missing_fields", "not_materialized", "unavailable", "no_common_templates"}:
        return f"profile_template_fields.comparison_status 非法: {status!r}"
    if status not in {"matched", "missing_fields"}:
        return f"profile_template_fields 不可比較: {status}"
    if type(profile_check.get("check")) is not str or profile_check["check"] != "profile_template_fields":
        return "profile_template_fields check 名稱無效"
    if type(profile_check.get("ok")) is not bool:
        return "profile_template_fields.ok 必須為真 boolean"
    if type(profile_check.get("advisory")) is not bool or profile_check["advisory"] is not True:
        return "profile_template_fields.advisory 必須為 True"
    if profile_check["reason"] is not None and type(profile_check["reason"]) is not str:
        return "profile_template_fields.reason 必須為字串或 null"
    if profile_check["reason"] is not None:
        return "可比較的 profile_template_fields.reason 必須為 null"
    try:
        compared = _canonicalize_field_list(profile_check["compared_templates"],
                                            label="profile_template_fields.compared_templates")
    except ValueError as exc:
        return str(exc)
    if compared != expected_common:
        return f"compared_templates 不符預期: got={compared}, expected={expected_common}"
    missing = profile_check["missing_fields"]
    if type(missing) is not dict or any(type(template) is not str for template in missing):
        return "profile_template_fields.missing_fields 必須為 object[str, list[str]]"
    try:
        normalized_missing = {
            template: _canonicalize_field_list(fields, label=f"missing_fields[{template!r}]")
            for template, fields in missing.items()
        }
    except ValueError as exc:
        return str(exc)
    if normalized_missing != expected_missing:
        return f"missing_fields 不符預期: got={normalized_missing}, expected={expected_missing}"
    has_missing = any(normalized_missing.values())
    expected_status = "missing_fields" if has_missing else "matched"
    expected_ok = not has_missing
    if status != expected_status or profile_check["ok"] is not expected_ok:
        return "comparison_status、ok 與 missing_fields 集合不一致"
    return None


def judge_doctor(check_id: str, doctor: dict[str, Any] | None, *, require_pairing: bool,
                 profile_policy: dict[str, Any] | None = None) -> dict[str, Any]:
    if profile_policy is None:
        return row(check_id, "FAIL", "缺少明確的 profile_policy；不得退回寬鬆判定")
    try:
        policy_supported, expected_common, expected_missing = _validate_profile_policy(profile_policy)
    except (ValueError, KeyError, TypeError) as exc:
        return row(check_id, "FAIL", f"profile_policy 無效: {exc}")
    if not isinstance(doctor, dict) or not isinstance(doctor.get("checks"), list):
        return row(check_id, "FAIL", "doctor 輸出不可解析")
    if type(doctor.get("ok")) is not bool:
        return row(check_id, "FAIL", "doctor.ok 必須為 boolean")
    checks = doctor["checks"]
    if any(type(check) is not dict for check in checks):
        return row(check_id, "FAIL", "doctor.checks 含非 object 項目")
    for check in checks:
        if type(check.get("check")) is not str or not check["check"] \
                or type(check.get("ok")) is not bool or type(check.get("advisory")) is not bool:
            return row(check_id, "FAIL", "doctor check 的名稱、ok、advisory 型別無效")
    hard = sorted(c["check"] for c in checks if not c["ok"] and not c["advisory"])
    advisory = sorted(c["check"] for c in checks if not c["ok"] and c["advisory"])
    pairing = next((c for c in checks if c["check"] == "version_pairing"), None)
    detail = {
        "ok": doctor["ok"],
        "failed": hard,
        "advisory_failed": advisory,
        "version_pairing": None if pairing is None else pairing["ok"],
        "profile_policy": {
            "policy_id": profile_policy["policy_id"],
            "phase": profile_policy["phase"],
            "migration_policy_id": profile_policy["migration_policy_id"],
            "expected_common_templates": expected_common,
            "expected_missing_fields": expected_missing,
            "allowed_migration_fields": profile_policy["allowed_migration_fields"],
        },
    }
    if hard or doctor["ok"] is not True:
        return row(check_id, "FAIL", "doctor 有非 advisory 檢查失敗", **detail)

    profile_checks = [c for c in checks if c["check"] == "profile_template_fields"]
    if policy_supported:
        if len(profile_checks) != 1:
            return row(check_id, "FAIL", "profile_template_fields 必須恰好出現一次",
                       profile_check_count=len(profile_checks), **detail)
        profile_check = profile_checks[0]
        payload_error = _profile_check_payload_error(
            profile_check,
            expected_common=expected_common,
            expected_missing=expected_missing,
        )
        if payload_error is not None:
            return row(check_id, "FAIL", payload_error, profile_check=profile_check, **detail)
        allowed = set(ALLOWED_ADVISORY_FAILURES) | {"profile_template_fields"}
    else:
        if profile_checks:
            return row(check_id, "FAIL", "不支援此 check 的政策下，doctor 不得輸出 profile_template_fields",
                       profile_check_count=len(profile_checks), **detail)
        allowed = set(ALLOWED_ADVISORY_FAILURES)

    extra_adv = sorted(set(advisory) - allowed)
    if extra_adv:
        return row(check_id, "FAIL", f"doctor advisory 失敗超出允許集合 {sorted(allowed)}", **detail)
    if require_pairing and (pairing is None or pairing["ok"] is not True):
        return row(check_id, "FAIL", "release 安裝的 doctor 缺 version_pairing 或未通過", **detail)
    return row(check_id, "PASS", None, **detail)


def judge_refusal_untouched(check_id: str, before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    """setup 拒絕時：daemon PID、入口 symlink 目標與設定檔雜湊都必須與拒絕前相同。"""
    diffs = [key for key in ("daemon_pids", "entries", "files") if before.get(key) != after.get(key)]
    if not before.get("daemon_pids"):
        return row(check_id, "INSUFFICIENT", "拒絕前沒有執行中的舊 daemon，無法驗證", before=before)
    if diffs:
        return row(check_id, "FAIL", "setup 拒絕後安裝現場已被改動", changed=diffs, before=before, after=after)
    return row(check_id, "PASS", None, kept=["daemon_pids", "entries", "files"])


def judge_refusal(check_id: str, before: dict[str, Any], after: dict[str, Any], body: dict[str, Any] | None,
                  expected: dict[str, str]) -> dict[str, Any]:
    """拒絕型檢查：現場須未改動（judge_refusal_untouched），且回應欄位須逐一等於 expected，否則 FAIL。"""
    body = body if isinstance(body, dict) else {}
    result = judge_refusal_untouched(check_id, before, after)
    got = {key: body.get(key) for key in expected}
    result["detail"]["refusal"] = got
    if result["verdict"] != "PASS":
        return result
    mismatched = sorted(key for key, value in expected.items() if got[key] != value)
    if mismatched:
        return row(check_id, "FAIL", "拒絕原因與規格不符", expected=dict(expected), refusal=got, mismatched=mismatched)
    return result


def judge_upgrade_running_refusal(check_id: str, before: dict[str, Any], after: dict[str, Any],
                                  body: dict[str, Any] | None, *, legacy: bool) -> dict[str, Any]:
    """舊 daemon 執行中直接 setup 卻被拒絕：0.3.x（legacy）daemon 依 OD-48 不得再拒絕 → FAIL；
    其他不支援交接的 daemon 才沿用 REFUSAL_LEGACY_HANDOFF 的拒絕判定。"""
    if legacy:
        body = body if isinstance(body, dict) else {}
        return row(check_id, "FAIL", "OD-48：0.3.x daemon 執行中的 setup 必須改走舊版停止路徑，不得拒絕",
                   outcome="refused", refusal={k: body.get(k) for k in ("error_code", "probe", "reason", "phase")})
    return judge_refusal(check_id, before, after, body, REFUSAL_LEGACY_HANDOFF)


def _step_detail(body: dict[str, Any], name: str) -> dict[str, Any]:
    report = body.get("install") or body.get("update") or {}
    step = next((s for s in report.get("steps") or [] if isinstance(s, dict) and s.get("step") == name), {})
    detail = step.get("detail")
    return detail if isinstance(detail, dict) else {}


def judge_legacy_direct_setup(check_id: str, *, setup_rc: int, body: dict[str, Any] | None, old_pids: list[int],
                              old_alive_after: list[int], status_after: dict[str, Any] | None, instances_after: list[int],
                              cfg_before: dict[str, str], cfg_after: dict[str, str], overlaps: list[dict[str, Any]],
                              new_version: str = "0.4.0", old_version: str = "0.3.2",
                              expected_overwrites: dict[str, str] | None = None,
                              cfg_before_bytes: dict[str, bytes] | None = None,
                              cfg_after_bytes: dict[str, bytes] | None = None,
                              candidate_python: str | Path | None = None,
                              fallback_python: str | Path | None = None) -> dict[str, Any]:
    """OD-48：0.3.2 daemon 執行中直接 setup → 成功切換、舊 daemon 行程樹結束、新 daemon 由 setup 自己啟動
    （判定在 driver 任何啟動動作之前取樣；setup 沒啟動就 FAIL）、config／profiles 逐位元組保留、無兩個 daemon 重疊。"""
    body = body if isinstance(body, dict) else {}
    report = body.get("install") or body.get("update") or {}
    legacy = _step_detail(body, "stop_supervisor").get("legacy_stop") or {}
    started = _step_detail(body, "start_and_verify").get("started")
    status = status_after if isinstance(status_after, dict) else {}
    if cfg_before_bytes is None or cfg_after_bytes is None:
        missing_profile_bytes = sorted(
            path for path in cfg_before
            if path in cfg_after and cfg_before[path] != cfg_after[path]
            and _p290_is_system_profile_path(path)
            and (cfg_before_bytes is None or cfg_after_bytes is None
                 or path not in cfg_before_bytes or path not in cfg_after_bytes)
        )
        if missing_profile_bytes:
            preserved = row(
                check_id, "FAIL", "system profile 變更缺少前後 bytes，無法驗證精確遷移",
                files=len(cfg_before), missing=sorted(set(cfg_before) - set(cfg_after)),
                changed=missing_profile_bytes, added=sorted(set(cfg_after) - set(cfg_before)),
                package_updated=[], p290_migrated=[],
                p290_rejected={path: "migration bytes unavailable" for path in missing_profile_bytes},
            )
        else:
            preserved = judge_files_preserved(check_id, cfg_before, cfg_after, expected_overwrites)
    else:
        preserved = judge_files_preserved_with_p290_migration(
            check_id, cfg_before, cfg_after,
            before_bytes=cfg_before_bytes, after_bytes=cfg_after_bytes,
            expected_overwrites=expected_overwrites,
            candidate_python=candidate_python, fallback_python=fallback_python,
        )
    detail = {"setup_rc": setup_rc, "op": report.get("op"), "to_version": report.get("to_version"),
              "legacy_stop": legacy, "started_by_setup": started, "old_pids": list(old_pids),
              "old_alive_after": list(old_alive_after), "daemon_version_after": status.get("version"),
              "daemon_pid_after": status.get("pid"), "instances_after": list(instances_after),
              "overlaps": overlaps[:20], "config": preserved["detail"], "error_code": body.get("error_code"),
              "refusal_reason": body.get("reason")}
    if not old_pids:
        return row(check_id, "INSUFFICIENT", "setup 前沒有執行中的 0.3.2 daemon，無法驗證", **detail)
    if setup_rc != 0 or body.get("ok") is not True or report.get("to_version") != new_version:
        return row(check_id, "FAIL", "0.3.2 daemon 執行中直接 setup 未成功切換", **detail)
    if legacy.get("method") not in LEGACY_STOP_METHODS or legacy.get("from_version") != old_version:
        return row(check_id, "FAIL", "報告缺少 legacy_stop 或停止手段／來源版本不符", **detail)
    if old_alive_after:
        return row(check_id, "FAIL", "舊 daemon 行程樹在 setup 完成後仍存在", **detail)
    if started is not True or status.get("version") != new_version or instances_after != [status.get("pid")]:
        return row(check_id, "FAIL", "新 daemon 不是由 setup 啟動（driver 不得代啟）或未唯一執行", **detail)
    if preserved["verdict"] != "PASS":
        return row(check_id, "FAIL", "既有設定或 profile 遺失／被改寫", **detail)
    if overlaps:
        return row(check_id, "FAIL", "升級期間同一時間出現兩個以上 serialwrapd 實例（two-reader）", **detail)
    return row(check_id, "PASS", None, **detail)


def judge_seed(check_id: str, *, rcs: list[int], baseline: dict[str, Any], config_files: Iterable[str]) -> dict[str, Any]:
    """基線須含 SEED_ALIASES、SEED_BINDINGS 已生效（session list 的 by-id 為重綁值）與 SEED_CONFIG_FILES。"""
    names = {a.get("alias") for a in baseline.get("aliases") or []}
    sessions = list(baseline.get("sessions") or [])
    bound = {s.get("session_id"): s.get("device_by_id") for s in sessions}
    files = set(config_files)
    missing_aliases = sorted(SEED_ALIASES - names)
    bindings_missing = sorted(sid for sid, dev in SEED_BINDINGS.items() if bound.get(sid) != dev)
    missing_files = sorted(SEED_CONFIG_FILES - files)
    detail = {"rcs": list(rcs), "aliases": sorted(map(str, names)), "sessions": sessions,
              "config_files": sorted(files)}
    if any(rc != 0 for rc in rcs) or missing_aliases or bindings_missing or missing_files:
        return row(check_id, "FAIL", "無法建立 alias／binding／profile 基線", missing_aliases=missing_aliases,
                   bindings_missing=bindings_missing, missing_files=missing_files, **detail)
    return row(check_id, "PASS", None, **detail)


# 與 sw_core.version.FINGERPRINT_HEX_LEN、release manifest 的 code_fingerprint 相同：12 位小寫十六進位。
FINGERPRINT_HEX_LEN = 12
_FINGERPRINT_RE = re.compile(rf"[0-9a-f]{{{FINGERPRINT_HEX_LEN}}}\Z")


def cli_version_identifies(text: str | None, version: str) -> bool:
    """``--version`` 整行是否指認 ``version``。

    Python 基線 ``format_version_with_fingerprint`` 只輸出兩種整行：``serialwrap <version>``，
    或 ``serialwrap <version> (code <12 位小寫十六進位>)``。版本號必須整段相等；指紋可缺，
    出現時長度、字元與括號都必須與基線一致。較長版本號、多餘尾碼、大寫或過短指紋都不是該版本。
    """
    if not isinstance(text, str) or not isinstance(version, str) or not version:
        return False
    if any(ch.isspace() for ch in version) or "(" in version or ")" in version:
        return False
    plain = f"serialwrap {version}"
    if text == plain:
        return True
    prefix = plain + " (code "
    if not text.startswith(prefix) or not text.endswith(")") or text.count(" ") != 3:
        return False
    fingerprint = text[len(prefix):-1]
    return _FINGERPRINT_RE.fullmatch(fingerprint) is not None


def judge_rollback_success(check_id: str, *, cli_version: str | None, daemon_version: str | None,
                           cfg_before: dict[str, str], cfg_after: dict[str, str], old_version: str = "0.3.2") -> dict[str, Any]:
    """setup --rollback 成功路徑：CLI 與 daemon 都回到 old_version，且設定逐位元組保留。"""
    preserved = judge_files_preserved(check_id, cfg_before, cfg_after)
    detail = {"outcome": "rolled_back", "cli_version": cli_version, "daemon_version": daemon_version,
              "config": preserved["detail"]}
    ok = (cli_version_identifies(cli_version, old_version) and daemon_version == old_version
          and preserved["verdict"] == "PASS")
    return row(check_id, "PASS" if ok else "FAIL", None if ok else f"setup --rollback 未完整回到 {old_version}", **detail)


def judge_install_sh(check_id: str, *, rc: int, body: dict[str, Any] | None, output: str, pipx_venv_left: bool,
                     leftover_tmp: list[str], new_version: str = "0.4.0", retired: bool = False) -> dict[str, Any]:
    """install.sh 升級：rc 0、setup 回 install→new_version、暫存目錄已清除；舊 pipx venv 依 bundle 形狀判定——
    含 Python daemon 者印出移除提示但保留，不含者（retired）已移除並說明。"""
    body = body if isinstance(body, dict) else {}
    install = body.get("install") or {}
    problems = []
    if rc != 0:
        problems.append("rc")
    if body.get("ok") is not True or install.get("op") != "install" or install.get("to_version") != new_version:
        problems.append("setup")
    if retired:
        if PIPX_REMOVED_NOTE not in output:
            problems.append("pipx_removed_note")
        if pipx_venv_left:
            problems.append("pipx_left")
    else:
        if PIPX_UNINSTALL_HINT not in output:
            problems.append("pipx_hint")
        if not pipx_venv_left:
            problems.append("pipx_removed")
    if leftover_tmp:
        problems.append("tmp_left")
    detail = {"rc": rc, "op": install.get("op"), "to_version": install.get("to_version"),
              "error_code": body.get("error_code"), "pipx_venv_left": pipx_venv_left, "retired": retired, "leftover_tmp": leftover_tmp,
              "problems": problems}
    if problems:
        return row(check_id, "FAIL", "install.sh 升級未符合 OD-50：" + "、".join(problems), **detail)
    return row(check_id, "PASS", None, **detail)


def overall_verdict(rows: list[dict[str, Any]], required: Iterable[str] = REQUIRED_CHECKS) -> str:
    """任一 FAIL 或檢查 id 重複 → FAIL；缺必要檢查（預設為升級情境完整集合 REQUIRED_CHECKS）或任一 INSUFFICIENT
    → INSUFFICIENT；否則 PASS。"""
    ids = [r.get("id") for r in rows]
    if len(ids) != len(set(ids)) or any(r.get("verdict") == "FAIL" for r in rows):
        return "FAIL"
    if set(required) - set(ids) or any(r.get("verdict") != "PASS" for r in rows):
        return "INSUFFICIENT"
    return "PASS"


def judge_attached_legacy_setup(check_id: str, *, setup_rc: int, body: dict[str, Any] | None, elapsed_s: float,
                                status_after: dict[str, Any] | None, old_pids: list[int], old_alive_after: list[int],
                                new_version: str) -> dict[str, Any]:
    """attached-legacy：setup 成功切換、耗時有界、舊 daemon 行程樹結束、新 daemon 為 new_version。"""
    body = body or {}
    ok = (setup_rc == 0 and body.get("ok") is True and elapsed_s < ATTACHED_LEGACY_MAX_SETUP_S
          and not old_alive_after and bool(status_after) and status_after.get("version") == new_version)
    reason = None if ok else (
        f"setup rc={setup_rc} error_code={body.get('error_code')} 耗時 {elapsed_s:.1f}s"
        f"（上限 {ATTACHED_LEGACY_MAX_SETUP_S:.0f}s）；舊行程存活={old_alive_after}")
    # 失敗時 legacy_stop 只在 stop_supervisor 步驟、detail 只在 install／update 報告內；頂層有就用頂層。
    report = body.get("install") or body.get("update") or {}
    legacy_stop = body.get("legacy_stop") or _step_detail(body, "stop_supervisor").get("legacy_stop")
    detail = body.get("detail") or report.get("detail")
    return row(check_id, "PASS" if ok else "FAIL", reason, setup_rc=setup_rc, elapsed_s=round(elapsed_s, 1),
               error_code=body.get("error_code"), reason_code=body.get("reason"), message=body.get("message"),
               detail=detail, legacy_stop=legacy_stop, old_pids=old_pids,
               old_alive_after=old_alive_after, daemon_version_after=(status_after or {}).get("version"))
