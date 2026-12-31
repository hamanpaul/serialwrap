"""OD-33 R2(b)：容器內升級驗證 driver（以 root 執行，產品命令一律以 swtest 身分經 runuser 執行）。

流程（每種監管模式一個全新容器）：pipx 安裝 0.3.2 正式版並 setup → 建立 profile／alias／binding →
舊 daemon 執行中直接以新版（`NEW_VERSION`）bundle setup（不得 two-reader、拒絕時不得動到現場）→ 停舊 daemon 後 setup →
驗證入口取代、設定保留、監管 reconcile、狀態相容與 doctor → `setup --rollback` → 手動降級回 0.3.2 →
重新升級。全程以 /proc 取樣監看 serialwrapd 實例數。判定見 upgrade_checks.py。

systemd-system（OD-48 SPEC-GAP #10）只跑「0.3.2 daemon 執行中直接 `setup --system --with-sudo`」成功路徑：
0.3.2 以 `setup --system --with-sudo` 安裝 system unit（swtest 免密碼 sudo）→ 建立 profile／alias／binding →
新版直接 setup → 入口、設定、監管與 doctor 驗證；必要檢查見 `REQUIRED_CHECKS_SYSTEMD_SYSTEM`。

`--scenario install-sh`（OD-50）：pipx 安裝 0.3.2 並建立基線 → 停 0.3.2 daemon → 以 swtest 執行新
`install.sh --bundle <新版 release 候選 tarball> -- <模式旗標>` → 驗證入口、設定、daemon、doctor 與舊 pipx 提示。
必要檢查見 upgrade_checks.REQUIRED_INSTALL_SH_CHECKS；只支援 systemd-user 與 on-demand（systemd-system 不在此情境）。
舊 daemon 執行中直接 setup 由預設升級情境的 legacy_handoff_direct_setup（OD-48）驗證。

`--scenario attached-legacy`（0.4.1 前置）：只支援 systemd-user。0.3.2 daemon 以 passthrough profile attach 一個 PTY 假裝置
（attached_paths 非空），同 uid 有 `systemd --user` 與 `(sd-pam)`；先確認 fd 掃描回 Permission，再斷言 0.4.x 的 setup
成功切換且耗時有界。必要檢查見 upgrade_checks.REQUIRED_ATTACHED_LEGACY_CHECKS。

只依賴標準函式庫與同目錄的 upgrade_checks（容器內以系統 python3 執行）。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from typing import Any

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import upgrade_checks as uc  # noqa: E402

USER = "swtest"
HOME = pathlib.Path("/home/swtest")
BIN = HOME / ".local" / "bin"
CONFIG = HOME / ".config" / "serialwrap"
VERSIONS = HOME / ".local" / "share" / "serialwrap" / "versions"
BACKUPS = HOME / ".local" / "share" / "serialwrap" / "backups"
UNIT_DIR = HOME / ".config" / "systemd" / "user"
SYSTEM_UNIT_DIR = pathlib.Path("/etc/systemd/system")
SYSTEM_PROFILE_DIR = pathlib.Path("/etc/serialwrap/profiles")
OLD_VERSION = "0.3.2"


def _new_version() -> str:
    """讀取 checkout 的 VERSION；容器端由 host runner 明確傳入同一版號。"""
    version_file = pathlib.Path(__file__).resolve().parents[2] / "VERSION"
    if version_file.is_file():
        return version_file.read_text(encoding="utf-8").strip()
    configured = os.environ.get("SW_UPGRADE_NEW_VERSION", "").strip()
    if configured:
        return configured
    raise RuntimeError("容器端缺少 SW_UPGRADE_NEW_VERSION（必須等於 host VERSION）")


NEW_VERSION = _new_version()
ENTRY_NAMES = ("serialwrap", "serialwrapd")
RUNUSER = shutil.which("runuser") or "/usr/sbin/runuser"
# `daemon stop` 之後等舊 daemon 行程樹與 socket 消失的上限（秒）；逾時該步驟判 FAIL（on-demand 預熱競態裁決）。
STOP_WAIT_S = 60.0


def parse_proc_cmdline(data: bytes) -> list[str]:
    """解析 /proc/<pid>/cmdline，先移除結尾 NUL，避免 argv 多出空字串。"""
    payload = data.rstrip(b"\0")
    if not payload:
        return []
    return [part.decode("utf-8", "replace") for part in payload.split(b"\0")]


def sha256_file(path: pathlib.Path) -> str:
    """以串流方式計算 CLI 位元組摘要，證明安裝副本與 bundle 候選一致。"""
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find_exact_path_file(file_name: str, path_value: str) -> pathlib.Path | None:
    """依 PATH 順序找第一個名稱完全相同的檔案，不套用平台可執行副檔名規則。"""
    if not path_value:
        return None
    for raw_entry in path_value.split(os.pathsep):
        candidate = pathlib.Path(raw_entry or os.curdir) / file_name
        if candidate.is_file():
            return candidate
    return None


def _read_proc_exe_as_user(proc_exe: pathlib.Path, user: str) -> str:
    """以 daemon 所屬使用者讀 /proc/<pid>/exe，處理容器內缺少 CAP_SYS_PTRACE 的情況。"""
    proc = subprocess.run(
        [RUNUSER, "-u", user, "--preserve-environment", "--", "readlink", "-f", str(proc_exe)],
        capture_output=True, text=True, timeout=10, check=False,
    )
    if proc.returncode != 0:
        raise PermissionError(proc.stderr.strip() or f"runuser readlink rc={proc.returncode}")
    target = proc.stdout.rstrip("\n")
    if not target:
        raise FileNotFoundError(f"runuser 未回報 {proc_exe} 的目標路徑")
    return target


def classify_bundle_source(
    exe_path: str | None,
    argv: list[str],
    expected_version_dir: pathlib.Path,
) -> dict[str, Any]:
    """純函式：只以 executable 路徑是否位於候選版本目錄下判定 bundle 來源。"""
    expected = pathlib.PurePath(os.path.normpath(str(expected_version_dir)))
    executable = pathlib.PurePath(os.path.normpath(exe_path)) if exe_path else None
    from_bundle = executable is not None and (executable == expected or expected in executable.parents)
    return {
        "from_bundle": from_bundle,
        "exe_path": str(executable) if executable is not None else None,
        "argv_mentions_bundle": any(str(expected) in arg for arg in argv),
    }


def bundle_source_evidence(
    pid: int,
    argv: list[str],
    *,
    proc_root: pathlib.Path = pathlib.Path("/proc"),
    expected_version_dir: pathlib.Path = VERSIONS / NEW_VERSION,
    daemon_user: str = USER,
) -> dict[str, Any]:
    """依 daemon 的實際 executable 路徑判斷來源；argv 只留作診斷，不參與判定。"""
    proc_exe = pathlib.Path(proc_root) / str(pid) / "exe"
    read_method = "proc_exe"
    try:
        try:
            target = os.readlink(proc_exe)
        except PermissionError:
            target = _read_proc_exe_as_user(proc_exe, daemon_user)
            read_method = f"runuser:{daemon_user}"
        exe_path = pathlib.Path(target).resolve(strict=True)
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        classification = classify_bundle_source(None, argv, expected_version_dir)
        return {
            **classification,
            "exe_read_method": "unavailable",
            "exe_read_error": f"{type(exc).__name__}: {exc}",
        }

    return {
        **classify_bundle_source(str(exe_path), argv, expected_version_dir),
        "exe_read_method": read_method,
        "exe_read_error": None,
    }


BENCH_PROFILE = """\
profiles:
  shellboard:
    platform: shell
    prompt_regex: "# $"
    timeout_s: 15
targets:
  - act_no: 7
    com: COM7
    profile: shellboard
    device_by_id: /dev/serial/by-id/usb-UPGRADE_TEST-if00-port0
"""


# 以 swtest 身分重現 `uart_holders_same_uid` 的掃描（crates/sw-pal/src/proc_scan/posix.rs scan_fd_holders）：
# 列舉同 uid 行程，讀 /proc/<pid>/fd 並對每個 fd 做 stat（跟隨連結）；任何 PermissionError 即該行程使掃描回 Permission。
# 輸出 JSON：每個行程的 comm、cmdline 與 fd 目錄／fd 條目是否被拒，以及持有目標 tty 的 pid。
SCAN_PROBE = r"""
import json, os, sys
targets = [os.stat(p) for p in sys.argv[1:]]
me = os.getuid()
out = {"uid": me, "procs": [], "holders": []}
for name in sorted((n for n in os.listdir("/proc") if n.isdigit()), key=int):
    pid = int(name)
    try:
        if os.stat(f"/proc/{pid}").st_uid != me:
            continue
        comm = open(f"/proc/{pid}/comm").read().strip()
        cmdline = open(f"/proc/{pid}/cmdline", "rb").read().replace(b"\0", b" ").decode("utf-8", "replace").strip()
    except OSError:
        continue
    rec = {"pid": pid, "comm": comm, "cmdline": cmdline, "fd_dir_denied": False, "fd_entries_denied": 0}
    try:
        entries = os.listdir(f"/proc/{pid}/fd")
    except PermissionError:
        rec["fd_dir_denied"] = True
        entries = []
    except OSError:
        continue
    for fd in entries:
        try:
            st = os.stat(f"/proc/{pid}/fd/{fd}")
        except PermissionError:
            rec["fd_entries_denied"] += 1
            continue
        except OSError:
            continue
        if any(st.st_rdev == t.st_rdev and st.st_ino == t.st_ino and st.st_dev == t.st_dev for t in targets):
            out["holders"].append(pid)
    rec["denied"] = rec["fd_dir_denied"] or rec["fd_entries_denied"] > 0
    out["procs"].append(rec)
out["status"] = "Permission" if any(r["denied"] for r in out["procs"]) else "Ok"
print(json.dumps(out))
"""

ATTACHED_PROFILE = """\
profiles:
  passthru:
    platform: passthrough
targets:
  - act_no: 1
    com: COM1
    profile: passthru
    device_by_id: /dev/serial/by-id/usb-UPGRADE_ATTACHED-if00-port0
"""
ATTACHED_BY_ID = pathlib.Path("/dev/serial/by-id/usb-UPGRADE_ATTACHED-if00-port0")


JUDGE_VENV = pathlib.Path("/opt/sw-judge-venv")


def _bundle_is_retired(manifest_path: pathlib.Path) -> bool:
    """manifest 是否標記不含 Python daemon；缺檔或標記不完整一律視為含 runtime 的 bundle。"""
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return isinstance(manifest, dict) and manifest.get("stage") == "3" \
        and manifest.get("retirement") == {"python_daemon": "removed"}


class Driver:
    def __init__(self, mode: str, wheel: pathlib.Path, bundle: pathlib.Path, out: pathlib.Path, *,
                 scenario: str = "upgrade", installer: pathlib.Path | None = None,
                 bundle_tarball: pathlib.Path | None = None,
                 profile_policies: dict[str, dict[str, Any]],
                 profile_policy_evidence: dict[str, Any]) -> None:
        if set(profile_policies) != {"old", "new", "downgrade"}:
            raise ValueError("Driver 必須保存 old/new/downgrade 三種明確 profile policy")
        self.mode = mode
        self.scenario = scenario
        self.installer = installer
        self.bundle_tarball = bundle_tarball
        self.profile_policies = profile_policies
        self.profile_policy_evidence = profile_policy_evidence
        self.doctor_profile_dir = SYSTEM_PROFILE_DIR if mode == "systemd-system" else CONFIG / "profiles"
        self.doctor_evidence: list[dict[str, Any]] = []
        self.cli_asset_evidence: list[dict[str, Any]] = []
        self.flag = {"systemd-user": "--user", "systemd-system": "--system"}.get(mode, "--on-demand")
        self.setup_args = [self.flag, "--with-sudo"] if mode == "systemd-system" else [self.flag]
        self.wheel = wheel
        self.bundle = bundle
        self.new_cli = bundle / "bin" / "serialwrap"
        version_root = bundle / "versions" / NEW_VERSION
        # 不含 Python daemon 的 bundle（stage 3）沒有 py/：資產在 assets/，解析 YAML 改用 driver 自建的 venv（只供判定）。
        self.retired = _bundle_is_retired(version_root / "release-manifest.json")
        self.profile_assets = version_root / "assets" / "profiles" if self.retired \
            else version_root / "py" / "sw_core" / "assets" / "profiles"
        self.candidate_python = JUDGE_VENV / "bin" / "python3" if self.retired else version_root / "py" / "bin" / "python3"
        self.out = out
        self.rows: list[dict[str, Any]] = []
        self.observations: list[dict[str, Any]] = []
        self.samples: list[tuple[float, list[int]]] = []
        self.cfg_before_bytes: dict[str, bytes] = {}
        self.cfg_after_migration: dict[str, str] | None = None
        self._stop = threading.Event()
        self.proc_root = pathlib.Path("/proc")
        self.stop_wait_s = STOP_WAIT_S
        self._log = (out / "steps.ndjson").open("a", encoding="utf-8")
        self.env = {
            "HOME": str(HOME), "USER": USER, "LOGNAME": USER, "SHELL": "/bin/bash", "LANG": "C.UTF-8",
            "XDG_RUNTIME_DIR": "/run/user/1000", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus",
            "PATH": f"{BIN}:/usr/local/bin:/usr/bin:/bin",
            "SERIALWRAP_PROFILE_DIR": str(self.doctor_profile_dir),
        }

    # ---------- 基礎 ----------
    def run(self, argv: list[str], *, timeout: float = 300.0, label: str = "") -> subprocess.CompletedProcess[str]:
        command = [RUNUSER, "-u", USER, "--preserve-environment", "--", *argv]
        t0 = time.monotonic()
        try:
            proc = subprocess.run(command, cwd=str(HOME), env=self.env, capture_output=True, text=True,
                                  timeout=timeout, check=False)
        except subprocess.TimeoutExpired as exc:
            proc = subprocess.CompletedProcess(command, 124, exc.stdout or "", f"timeout {timeout}s")
            if isinstance(proc.stdout, bytes):
                proc.stdout = proc.stdout.decode("utf-8", "replace")
        self._log.write(json.dumps({"label": label, "argv": argv, "rc": proc.returncode,
                                    "elapsed_s": round(time.monotonic() - t0, 3),
                                    "stdout": proc.stdout[-4000:], "stderr": proc.stderr[-4000:]},
                                   ensure_ascii=False, sort_keys=True) + "\n")
        self._log.flush()
        return proc

    @staticmethod
    def parse(proc: subprocess.CompletedProcess[str]) -> dict[str, Any] | None:
        for line in reversed(proc.stdout.strip().splitlines()):
            line = line.strip()
            if line.startswith("{"):
                try:
                    value = json.loads(line)
                except json.JSONDecodeError:
                    continue
                return value if isinstance(value, dict) else None
        return None

    def sw(self, *args: str, label: str = "", timeout: float = 300.0) -> subprocess.CompletedProcess[str]:
        """以 PATH 上的 serialwrap（目前生效的安裝）執行。"""
        return self.run(["serialwrap", *args], label=label or "serialwrap " + " ".join(args), timeout=timeout)

    def add(self, r: dict[str, Any]) -> None:
        self.rows.append(r)

    def entries(self) -> dict[str, str | None]:
        out: dict[str, str | None] = {}
        for name in ENTRY_NAMES:
            path = BIN / name
            out[name] = os.readlink(path) if path.is_symlink() else (str(path) if path.exists() else None)
        return out

    def cli_version(self) -> str:
        proc = self.sw("--version", label="version")
        return proc.stdout.strip()

    def daemon_status(self) -> dict[str, Any] | None:
        return self.parse(self.sw("daemon", "status", label="daemon status"))

    def wait_daemon(self, *, version: str | None, timeout: float = 60.0) -> dict[str, Any] | None:
        deadline = time.monotonic() + timeout
        status = None
        while time.monotonic() < deadline:
            status = self.daemon_status()
            if status and status.get("ok") and status.get("running") is not False and status.get("pid"):
                if version is None or status.get("version") == version:
                    return status
            time.sleep(0.5)
        return status

    def wait_no_daemon(self, timeout: float = 30.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not uc.scan_daemon_instances(self.proc_root):
                return True
            time.sleep(0.2)
        return False

    def stop_daemon(self, label: str) -> tuple[subprocess.CompletedProcess[str], dict[str, Any]]:
        """`serialwrap daemon stop` 後等舊 daemon 行程樹結束且 socket 移除（有界逾時 stop_wait_s）才回傳。

        0.3.2 的 daemon.stop 先回應，之後才關 server（刪 socket）、收尾 session 與鎖；行程結束前呼叫 `daemon start`
        會掃到舊行程而回 DAEMON_ALREADY_RUNNING_ELSEWHERE，之後沒有 daemon（Docker on-demand 預熱競態）。
        回傳的等待結果由呼叫端寫進該步驟判定列的 detail.stop_wait；gone 為 False 時該步驟判 FAIL。"""
        before = uc.daemon_process_tree(self.proc_root)
        config = CONFIG / "config.yaml"
        config_text = config.read_text(encoding="utf-8", errors="replace") if config.is_file() else ""
        sockets = uc.daemon_socket_paths(before, config_text, proc_root=self.proc_root)
        proc = self.sw("daemon", "stop", label=label)
        wait = uc.wait_daemon_gone(before, sockets, timeout=self.stop_wait_s, proc_root=self.proc_root)
        self._log.write(json.dumps({"label": label + "（等待舊 daemon 行程樹與 socket 消失）", "stop_wait": wait},
                                   ensure_ascii=False, sort_keys=True) + "\n")
        self._log.flush()
        return proc, wait

    @staticmethod
    def stop_wait_failed(label: str, wait: dict[str, Any]) -> subprocess.CompletedProcess[str]:
        """舊 daemon 逾時未結束時代替被略過的步驟（rc=124），使呼叫端的既有判定照常判 FAIL。"""
        return subprocess.CompletedProcess([label], 124, "", f"舊 daemon 未於 {wait.get('timeout_s')} 秒內結束，略過：{label}")

    def start_daemon(self, label: str) -> subprocess.CompletedProcess[str]:
        if self.mode == "systemd-user":
            return self.sw("service", "start", label=label)
        proc = self.sw("daemon", "start", label=label)
        if proc.returncode == 0 or not self.cli_version().endswith(OLD_VERSION):
            return proc
        # 0.3.2 既有缺陷：POSIX `daemon start` 固定以 site-packages 上一層的 serialwrapd.py 啟動，pipx wheel 不含該檔，
        # on-demand 模式必然 DAEMON_EXITED（與新版無關）。以前景模式確認特徵後，改用 pipx 的 serialwrapd 入口背景啟動。
        probe = self.run(["timeout", "10", "serialwrap", "daemon", "start", "--foreground"], label=label + "（前景診斷）")
        if "serialwrapd.py" not in probe.stderr:
            return proc
        self.observations.append({"id": "OBS-0.3.2-ONDEMAND-START", "phase": label,
                                  "detail": probe.stderr.strip()[-300:],
                                  "workaround": "setsid -f ~/.local/bin/serialwrapd（pipx 入口）"})
        log = HOME / ".local" / "state" / "serialwrapd-0.3.2.log"
        return self.run(["setsid", "-f", "sh", "-c", f'exec "$HOME/.local/bin/serialwrapd" >>"{log}" 2>&1 </dev/null'],
                        label=label + "（pipx 入口背景啟動）")

    def state_view(self) -> dict[str, Any]:
        aliases = self.parse(self.sw("alias", "list", label="alias list")) or {}
        sessions = self.parse(self.sw("session", "list", label="session list")) or {}
        return {"aliases": aliases.get("aliases") or [], "sessions": sessions.get("sessions") or []}

    def doctor(self, label: str, profile_policy: dict[str, Any]) -> dict[str, Any] | None:
        self.doctor_evidence.append({
            "label": label,
            "profile_path": str(self.doctor_profile_dir),
            "policy_id": profile_policy.get("policy_id"),
            "policy_phase": profile_policy.get("phase"),
            "migration_policy_id": profile_policy.get("migration_policy_id"),
        })
        return self.parse(self.sw("doctor", label=label))

    def verify_candidate_p290_asset(self, target_asset: pathlib.Path) -> dict[str, Any]:
        """驗證安裝中的 CLI 與 bundle 候選位元組一致，再用該 CLI 確認內嵌 p290 key。"""
        field = "timeout_recovery_keys"
        candidate_version = self.bundle / "versions" / NEW_VERSION
        cli_name = self.new_cli.name
        candidate_cli = candidate_version / "bin" / cli_name
        active_cli = find_exact_path_file(cli_name, self.env.get("PATH", ""))
        evidence: dict[str, Any] = {
            "candidate_cli_path": str(candidate_cli),
            "configured_cli_path": str(self.new_cli),
            "active_cli_path": str(active_cli) if active_cli else None,
            "installed_version_dir": None,
            "target_asset_path": str(target_asset),
            "field": field,
            "profile_check": None,
            "reported_missing_field": False,
            "candidate_cli_sha256": None,
            "active_cli_sha256": None,
        }

        resolution_errors: dict[str, dict[str, str]] = {}

        def resolve_evidence(
            label: str,
            path: pathlib.Path,
            evidence_key: str,
        ) -> pathlib.Path | None:
            try:
                resolved = path.resolve(strict=True)
            except OSError as exc:
                resolution_errors[label] = {"path": str(path), "error": type(exc).__name__}
                return None
            evidence[evidence_key] = str(resolved)
            return resolved

        configured_real = resolve_evidence("configured_cli", self.new_cli, "configured_cli_path")
        candidate_real = resolve_evidence("candidate_cli", candidate_cli, "candidate_cli_path")
        candidate_version_real = resolve_evidence(
            "candidate_version_dir", candidate_version, "candidate_version_dir",
        )
        bundle_real = resolve_evidence("bundle_dir", self.bundle, "bundle_dir")
        active_real = resolve_evidence("active_cli", active_cli, "active_cli_path") if active_cli else None
        installed_version_real = None
        if active_real is not None:
            installed_version_real = resolve_evidence(
                "installed_version_dir", active_real.parent.parent, "installed_version_dir",
            )
        if resolution_errors:
            first_error = next(iter(resolution_errors.values()))["error"]
            return uc.row("candidate_cli_p290_asset", "FAIL", "無法確認候選 CLI 路徑",
                          **evidence, path_error=first_error,
                          path_resolution_errors=resolution_errors)
        if candidate_real != configured_real:
            return uc.row("candidate_cli_p290_asset", "FAIL", "目前 CLI 並非本次候選版本",
                          **evidence)
        if active_real is None or installed_version_real is None \
                or active_real != installed_version_real / "bin" / cli_name \
                or installed_version_real.name != NEW_VERSION \
                or installed_version_real == candidate_version_real:
            return uc.row("candidate_cli_p290_asset", "FAIL", "目前 CLI 並非本次安裝的候選版本",
                          **evidence)
        try:
            installed_version_real.relative_to(bundle_real)
        except ValueError:
            pass
        else:
            return uc.row("candidate_cli_p290_asset", "FAIL", "目前 CLI 仍位於唯讀 bundle 來源",
                          **evidence)
        try:
            candidate_digest = sha256_file(candidate_real)
            active_digest = sha256_file(active_real)
        except OSError as exc:
            return uc.row("candidate_cli_p290_asset", "FAIL", "無法讀取候選 CLI 位元組",
                          **evidence, path_error=type(exc).__name__)
        evidence["candidate_cli_sha256"] = candidate_digest
        evidence["active_cli_sha256"] = active_digest
        if candidate_digest != active_digest:
            return uc.row("candidate_cli_p290_asset", "FAIL", "已安裝候選版本與 bundle 候選內容不一致",
                          **evidence)

        temp_root: pathlib.Path | None = None
        prior_profile_dir = self.env.get("SERIALWRAP_PROFILE_DIR")
        try:
            temp_root = pathlib.Path(tempfile.mkdtemp(prefix="sw-p290-cli-asset-"))
            os.chmod(temp_root, 0o755)
            profile_dir = temp_root / "profiles"
            profile_dir.mkdir(mode=0o755)
            (profile_dir / "default.yaml").write_text(
                "profiles:\n  prpl-template: {}\n", encoding="utf-8",
            )
            self.env["SERIALWRAP_PROFILE_DIR"] = str(profile_dir)
            proc = self.run([str(active_real), "doctor"], label="安裝候選 CLI 內嵌 p290 profile 資產檢查",
                            timeout=60.0)
            doctor = self.parse(proc) if proc.returncode == 0 else None
            checks = doctor.get("checks") if type(doctor) is dict else None
            matches = [check for check in checks if type(check) is dict
                       and check.get("check") == "profile_template_fields"] if type(checks) is list else []
            profile_check = matches[0] if len(matches) == 1 else None
            evidence["profile_check"] = profile_check
            missing = profile_check.get("missing_fields") if type(profile_check) is dict else None
            missing_for_template = missing.get("prpl-template") if type(missing) is dict else None
            reports_field = type(missing_for_template) is list and field in missing_for_template
            evidence["reported_missing_field"] = reports_field
            valid_shape = type(profile_check) is dict \
                and profile_check.get("comparison_status") == "missing_fields" \
                and "prpl-template" in (profile_check.get("compared_templates") or []) \
                and profile_check.get("ok") is False
            if proc.returncode != 0 or not valid_shape or not reports_field:
                reason = "候選 CLI 內嵌 profile 資產未確認包含 p290 欄位"
                if proc.returncode != 0:
                    reason = "候選 CLI doctor probe 失敗"
                return uc.row("candidate_cli_p290_asset", "FAIL", reason,
                              **evidence, doctor_rc=proc.returncode)
            return uc.row("candidate_cli_p290_asset", "PASS", None, **evidence,
                          doctor_rc=proc.returncode)
        except (OSError, UnicodeError, subprocess.SubprocessError) as exc:
            return uc.row("candidate_cli_p290_asset", "FAIL", "候選 CLI 內嵌資產 probe 無法完成",
                          **evidence, probe_error=type(exc).__name__)
        finally:
            if prior_profile_dir is None:
                self.env.pop("SERIALWRAP_PROFILE_DIR", None)
            else:
                self.env["SERIALWRAP_PROFILE_DIR"] = prior_profile_dir
            if temp_root is not None:
                shutil.rmtree(temp_root, ignore_errors=True)

    def judge_doctor(self, check_id: str, label: str, *, require_pairing: bool,
                     profile_policy: dict[str, Any]) -> dict[str, Any]:
        doctor = self.doctor(label, profile_policy)
        judged = uc.judge_doctor(check_id, doctor, require_pairing=require_pairing, profile_policy=profile_policy)
        if check_id in {"doctor_green_new", "reupgrade_doctor"}:
            expected_phase = "materialized" if self.mode == "systemd-system" else "migrated"
        else:
            expected_phase = {
                "doctor_green_old": "legacy_0_3_2",
                "doctor_green_downgrade": "downgrade",
            }.get(check_id)
        if expected_phase is None or profile_policy.get("phase") != expected_phase:
            result = uc.row(check_id, "FAIL", "driver phase 使用錯誤的 profile expectation policy",
                            expected_policy_phase=expected_phase, selected_policy_phase=profile_policy.get("phase"),
                            doctor_judgement=judged)
        else:
            result = judged
        if expected_phase in {"migrated", "materialized"}:
            expected_asset = pathlib.PurePosixPath("sw_core/assets/profiles/default.yaml")
            target_metadata = profile_policy.get("target_asset")
            configured_asset = pathlib.PurePosixPath(str(target_metadata.get("asset_path", ""))) \
                if type(target_metadata) is dict else pathlib.PurePosixPath(".")
            if type(target_metadata) is not dict or configured_asset != expected_asset:
                migration = uc.row("p290_profile_migration", "FAIL", "p290 target asset 路徑不符受控資產",
                                   target_asset_path=str(configured_asset), expected_asset_path=str(expected_asset))
            else:
                asset_path = self.profile_assets / expected_asset.name
                live_path = self.doctor_profile_dir / expected_asset.name
                candidate_asset = self.verify_candidate_p290_asset(asset_path)
                result.setdefault("detail", {})["candidate_cli_p290_asset"] = candidate_asset
                self.cli_asset_evidence.append({"check_id": check_id, **candidate_asset})
                if candidate_asset["verdict"] != "PASS":
                    result["verdict"] = "FAIL"
                    prior_reason = result.get("reason")
                    result["reason"] = "; ".join(part for part in
                                                 (prior_reason, candidate_asset.get("reason")) if part)
                candidate_python = self.candidate_python
                fallback_python = pathlib.Path(self.env.get("HOME", str(HOME))) / ".local" / "share" / "pipx" \
                    / "venvs" / "serialwrap" / "bin" / "python"
                migration = uc.judge_p290_profile_migration(
                    "p290_profile_migration", asset_path, live_path,
                    migration_policy_id=str(profile_policy.get("migration_policy_id", "")),
                    candidate_python=candidate_python, fallback_python=fallback_python,
                )
            result.setdefault("detail", {})["p290_profile_migration"] = migration
            if migration["verdict"] != "PASS":
                result["verdict"] = "FAIL"
                prior_reason = result.get("reason")
                result["reason"] = "; ".join(part for part in (prior_reason, migration["reason"]) if part)
        result.setdefault("detail", {})["doctor_profile_path"] = str(self.doctor_profile_dir)
        return result

    def systemctl_user(self, *args: str) -> subprocess.CompletedProcess[str]:
        return self.run(["systemctl", "--user", *args], label="systemctl --user " + " ".join(args), timeout=30)

    # ---------- 監看 ----------
    def _monitor(self) -> None:
        while not self._stop.is_set():
            self.samples.append((time.monotonic(), uc.scan_daemon_instances(self.proc_root)))
            time.sleep(0.02)

    def prepare_user_manager(self) -> None:
        subprocess.run(["loginctl", "enable-linger", USER], capture_output=True, check=False, timeout=30)
        subprocess.run(["systemctl", "start", "user@1000.service"], capture_output=True, check=False, timeout=60)
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline and not pathlib.Path("/run/user/1000/bus").exists():
            time.sleep(0.2)
        if not pathlib.Path("/run/user/1000/bus").exists():
            raise TimeoutError("systemd-user D-Bus 未於 30 秒內就緒")

    # ---------- 流程 ----------
    def phase_old_install(self) -> None:
        inst = self.run(["pipx", "install", "--pip-args", "--no-index --find-links=/opt/sw-old", str(self.wheel)],
                        label="pipx install 0.3.2", timeout=600)
        if self.mode == "systemd-system":
            # 0.3.2 既有缺陷：system unit 的 UMask=0117 使 daemon 自建的目錄缺 x 位元（0660），接著建立子目錄即
            # PermissionError、unit 反覆重啟。一般使用者先前以 on-demand 用過 serialwrap 時這些目錄已存在；此處以 swtest
            # 的一般 umask 前景啟動一次 0.3.2 daemon（隔離 socket）讓它自建全部目錄後結束，並記為觀察項（與新版無關）。
            # system unit 沒有 XDG_RUNTIME_DIR（RUN_DIR 落在 STATE_DIR/run），暖機須同樣不帶該變數。
            warm = self.run(["env", "-u", "XDG_RUNTIME_DIR", "timeout", "-s", "INT", "8", str(BIN / "serialwrapd"),
                             "--socket", "/tmp/sw-warmup.sock"],
                            label="0.3.2 daemon 前景暖機（建立目錄）", timeout=30)
            self.wait_no_daemon()
            self.observations.append({"id": "OBS-0.3.2-SYSTEM-UMASK", "phase": "old_install_0_3_2",
                                      "detail": "0.3.2 system unit UMask=0117：daemon 自建目錄為 0660，ensure_runtime_dirs／ttyMCU 目錄 PermissionError",
                                      "workaround": "以 swtest 一般 umask 前景啟動一次 0.3.2 daemon 建立目錄",
                                      "warmup_rc": warm.returncode})
        setup = self.sw("setup", *self.setup_args, label="0.3.2 setup")
        start = self.start_daemon("0.3.2 start") if self.mode == "on-demand" else None
        status = self.wait_daemon(version=OLD_VERSION)
        version = self.cli_version()
        ok = (inst.returncode == 0 and setup.returncode == 0 and (start is None or start.returncode == 0)
              and uc.cli_version_identifies(version, OLD_VERSION) and bool(status) and status.get("version") == OLD_VERSION)
        self.add(uc.row("old_install_0_3_2", "PASS" if ok else "FAIL", None if ok else "0.3.2 正式安裝或啟動失敗",
                        pipx_rc=inst.returncode, setup_rc=setup.returncode, cli_version=version,
                        daemon_version=(status or {}).get("version"), entries=self.entries()))

    def cfg_files(self) -> dict[str, str]:
        """設定快照：使用者 config；systemd-system 另含 system daemon 讀取的 /etc/serialwrap/profiles。"""
        files = uc.snapshot_files(CONFIG)
        if self.mode == "systemd-system":
            files.update({f"/etc/serialwrap/profiles/{k}": v for k, v in uc.snapshot_files(SYSTEM_PROFILE_DIR).items()})
        return files

    def cfg_file_bytes(self) -> dict[str, bytes]:
        """與 cfg_files 相同路徑集合的原始 bytes，供 p290 精確遷移判準使用。"""
        files = uc.snapshot_file_bytes(CONFIG)
        if self.mode == "systemd-system":
            files.update({f"/etc/serialwrap/profiles/{k}": v
                          for k, v in uc.snapshot_file_bytes(SYSTEM_PROFILE_DIR).items()})
        return files

    def capture_post_migration_config(self) -> None:
        """setup 成功後保存 rollback／降級必須逐位元組保留的基線。"""
        self.cfg_after_migration = self.cfg_files()

    def expected_overwrites(self) -> dict[str, str]:
        """S1-f3c66b4-1：system setup 每次以套件內 profiles 覆寫 /etc/serialwrap/profiles 同名檔（0.3.2 `sudo cp -r`
        同語意）。只允許這些檔案變成新 bundle 的權威內容（profile_assets）；其餘逐位元組比較。"""
        if self.mode != "systemd-system":
            return {}
        assets = self.profile_assets
        managed = getattr(self, "system_managed_profiles", set())
        return {f"/etc/serialwrap/profiles/{name}": digest for name, digest in uc.snapshot_files(assets).items()
                if name in managed}

    def phase_seed(self) -> None:
        (CONFIG / "profiles").mkdir(parents=True, exist_ok=True)
        bench = CONFIG / "profiles" / "bench.yaml"
        bench.write_text(BENCH_PROFILE, encoding="utf-8")
        subprocess.run(["chown", f"{USER}:{USER}", str(bench)], check=True)
        if self.mode == "systemd-system":
            # system daemon 固定讀 /etc/serialwrap/profiles（0.3.2 setup_cmd SYSTEM_PROFILE_DIR）；使用者 profile 另放一份。
            staging = HOME / ".local" / "share" / "serialwrap" / "system-profiles"
            self.system_managed_profiles = {str(p.relative_to(staging)) for p in staging.rglob("*") if p.is_file()} \
                if staging.is_dir() else set()
            self.observations.append({"id": "OBS-SYSTEM-PROFILES-MANAGED", "phase": "seed_user_data",
                                      "managed": sorted(self.system_managed_profiles),
                                      "note": "system setup 每次以套件內 profiles 覆寫 /etc/serialwrap/profiles 的同名檔（0.3.2 同語意）；這些檔案只允許變成新 bundle 的權威內容，遺失或其他內容判 FAIL"})
            SYSTEM_PROFILE_DIR.mkdir(parents=True, exist_ok=True)
            (SYSTEM_PROFILE_DIR / "bench.yaml").write_text(BENCH_PROFILE, encoding="utf-8")
        if self.mode == "systemd-system":
            restart = [self.run(["sudo", "systemctl", "restart", "serialwrap"], label="0.3.2 sudo systemctl restart")]
        elif self.mode == "systemd-user":
            restart = [self.sw("service", "restart", label="0.3.2 service restart")]
        else:
            stop, seed_wait = self.stop_daemon("0.3.2 daemon stop")
            start = self.start_daemon("0.3.2 daemon start") if seed_wait["gone"] \
                else self.stop_wait_failed("0.3.2 daemon start", seed_wait)
            restart = [stop, start]
        self.wait_daemon(version=OLD_VERSION)
        cmds = [
            self.sw("alias", "set", "--session-id", "shellboard:COM7", "--alias", "upgbench"),
            self.sw("session", "bind", "--selector", "COM7", "--device-by-id",
                    "/dev/serial/by-id/usb-UPGRADE_REBOUND-if00-port0"),
            self.sw("alias", "assign", "--by-id", "/dev/serial/by-id/usb-UPGRADE_PIN-if00-port0", "--alias", "pinned",
                    "--profile", "shellboard"),
        ]
        self.baseline = self.state_view()
        self.cfg_before = self.cfg_files()
        self.cfg_before_bytes = self.cfg_file_bytes()
        seed = uc.judge_seed("seed_user_data", rcs=[p.returncode for p in restart + cmds], baseline=self.baseline,
                             config_files=self.cfg_before)
        if self.mode == "on-demand":
            seed["detail"]["stop_wait"] = seed_wait
        self.add(seed)
        self.add(self.judge_doctor("doctor_green_old", "0.3.2 doctor", require_pairing=False,
                                   profile_policy=self.profile_policies["old"]))

    def _site(self) -> dict[str, Any]:
        return {"daemon_pids": uc.scan_daemon_instances(self.proc_root), "entries": self.entries(),
                "files": self.cfg_files()}

    @staticmethod
    def _start_ticks(pid: int) -> str | None:
        try:
            stat = pathlib.Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
        except OSError:
            return None
        fields = stat[stat.rfind(")") + 2:].split()
        return fields[19] if len(fields) > 19 else None

    def phase_upgrade_running(self) -> bool:
        before = self._site()
        old_status = self.daemon_status() or {}
        legacy = str(old_status.get("version") or OLD_VERSION).startswith("0.3.")
        old_ids = {pid: self._start_ticks(pid) for pid in before["daemon_pids"]}
        t0 = time.monotonic()
        proc = self.run([str(self.new_cli), "setup", *self.setup_args], label=f"{NEW_VERSION} setup（舊 daemon 執行中）", timeout=600)
        body = self.parse(proc) or {}
        if proc.returncode == 0 and body.get("ok"):
            self.capture_post_migration_config()
            # OD-48：在 driver 任何啟動動作之前取樣，確認新 daemon 由 setup 自己啟動。
            status = self.wait_daemon(version=NEW_VERSION, timeout=20.0)
            t1 = time.monotonic()
            alive = [pid for pid, ticks in old_ids.items() if ticks is not None and self._start_ticks(pid) == ticks]
            overlaps = [{"t": round(t - t0, 3), "pids": sorted(pids)} for t, pids in list(self.samples)
                        if t0 <= t <= t1 and len(pids) > 1]
            self.add(uc.row("upgrade_with_old_daemon_running", "PASS", None, outcome="switched"))
            self.add(uc.judge_legacy_direct_setup(
                "legacy_handoff_direct_setup", setup_rc=proc.returncode, body=body, old_pids=sorted(old_ids),
                old_alive_after=alive, status_after=status, instances_after=uc.scan_daemon_instances(self.proc_root),
                cfg_before=self.cfg_before, cfg_after=self.cfg_files(), overlaps=overlaps,
                new_version=NEW_VERSION, old_version=OLD_VERSION, expected_overwrites=self.expected_overwrites(),
                cfg_before_bytes=self.cfg_before_bytes, cfg_after_bytes=self.cfg_file_bytes(),
                candidate_python=self.candidate_python,
                fallback_python=HOME / ".local/share/pipx/venvs/serialwrap/bin/python"))
            return True
        self.observations.append({"id": "OBS-UPGRADE-LEGACY-HANDOFF", "phase": "upgrade_with_old_daemon_running",
                                  "error_code": body.get("error_code"), "probe": body.get("probe"),
                                  "message": body.get("message"), "hint": body.get("hint")})
        after = self._site()
        r = uc.judge_upgrade_running_refusal("upgrade_with_old_daemon_running", before, after, body, legacy=legacy)
        r["detail"]["outcome"] = "refused"
        self.add(r)
        self.add(uc.judge_legacy_direct_setup(
            "legacy_handoff_direct_setup", setup_rc=proc.returncode, body=body, old_pids=sorted(old_ids),
            old_alive_after=sorted(after["daemon_pids"]), status_after=None, instances_after=after["daemon_pids"],
            cfg_before=self.cfg_before, cfg_after=self.cfg_files(), overlaps=[],
            new_version=NEW_VERSION, old_version=OLD_VERSION, expected_overwrites=self.expected_overwrites(),
            cfg_before_bytes=self.cfg_before_bytes, cfg_after_bytes=self.cfg_file_bytes(),
            candidate_python=self.candidate_python,
            fallback_python=HOME / ".local/share/pipx/venvs/serialwrap/bin/python"))
        return False

    def phase_upgrade_after_stop(self, already: bool) -> None:
        if already:
            self.add(uc.row("upgrade_after_stop", "PASS", None, outcome="not_needed_handoff_succeeded"))
        else:
            stop, wait = self.stop_daemon("0.3.2 daemon stop")
            gone = wait["gone"]
            proc = self.run([str(self.new_cli), "setup", *self.setup_args], label=f"{NEW_VERSION} setup", timeout=600) if gone \
                else self.stop_wait_failed(f"{NEW_VERSION} setup", wait)
            body = self.parse(proc) or {}
            install = body.get("install") or {}
            ok = stop.returncode == 0 and gone and proc.returncode == 0 and body.get("ok") is True \
                and install.get("op") == "install" and install.get("to_version") == NEW_VERSION
            if proc.returncode == 0 and body.get("ok") is True:
                self.capture_post_migration_config()
            start_step = next((s for s in install.get("steps") or [] if s.get("step") == "start_and_verify"), {})
            if (start_step.get("detail") or {}).get("started") is False:
                self.observations.append({"id": "OBS-UPGRADE-NOT-STARTED", "phase": "upgrade_after_stop",
                                          "detail": start_step.get("detail")})
            self.add(uc.row("upgrade_after_stop", "PASS" if ok else "FAIL", None if ok else f"停舊 daemon 後 {NEW_VERSION} setup 失敗",
                            stop_rc=stop.returncode, old_gone=gone, setup_rc=proc.returncode,
                            op=install.get("op"), from_version=install.get("from_version"),
                            error_code=body.get("error_code"), backup_dir=install.get("backup_dir"), stop_wait=wait))
        self._judge_entries_and_config()

    def _judge_entries_and_config(self) -> None:
        # 入口：~/.local/bin 兩個入口改指新版版本目錄，舊 pipx 入口記錄在備份 entries.json
        entries = self.entries()
        target_dir = str(VERSIONS / NEW_VERSION / "bin")
        switched = all((entries.get(n) or "").startswith(target_dir + "/") for n in ENTRY_NAMES)
        version = self.cli_version()
        recorded = []
        for path in sorted(BACKUPS.glob(f"*-to-{NEW_VERSION}-*/entries.json")):
            try:
                recorded.extend(e.get("target") for e in json.loads(path.read_text(encoding="utf-8")))
            except (OSError, ValueError, AttributeError):
                pass
        pipx_recorded = any(isinstance(t, str) and "/pipx/venvs/serialwrap/" in t for t in recorded)
        ok = switched and uc.cli_version_identifies(version, NEW_VERSION) and pipx_recorded
        self.add(uc.row("entries_replaced", "PASS" if ok else "FAIL", None if ok else f"入口未切到 {NEW_VERSION} 或未記錄舊 pipx 入口",
                        entries=entries, cli_version=version, backup_targets=recorded,
                        pipx_venv_left=(HOME / ".local/share/pipx/venvs/serialwrap").is_dir()))
        cfg = uc.judge_files_preserved_with_p290_migration(
            "config_preserved_upgrade", self.cfg_before, self.cfg_files(),
            before_bytes=self.cfg_before_bytes, after_bytes=self.cfg_file_bytes(),
            expected_overwrites=self.expected_overwrites(),
            candidate_python=self.candidate_python,
            fallback_python=HOME / ".local/share/pipx/venvs/serialwrap/bin/python",
        )
        self.add(cfg)

    def phase_install_sh(self) -> None:
        """OD-50：停 0.3.2 daemon 後以新 install.sh 安裝新版 bundle tarball（離線 --bundle）。"""
        stop, wait = self.stop_daemon("0.3.2 daemon stop（install.sh 前）")
        gone = wait["gone"]
        ok = stop.returncode == 0 and gone
        self.add(uc.row("old_daemon_stopped", "PASS" if ok else "FAIL", None if ok else "0.3.2 daemon 未停止",
                        stop_rc=stop.returncode, old_gone=gone, instances=uc.scan_daemon_instances(self.proc_root),
                        stop_wait=wait))
        # 容器 /tmp 為 docker tmpfs（預設 noexec），解開的 bundle 無法執行：TMPDIR 改指 swtest 可執行的目錄
        tmpdir = HOME / ".cache" / "sw-install-tmp"
        self.run(["mkdir", "-p", str(tmpdir)], label="mkdir TMPDIR")
        self.env["TMPDIR"] = str(tmpdir)
        try:
            proc = self.run(["bash", str(self.installer), "--bundle", str(self.bundle_tarball), "--", self.flag],
                            label=f"install.sh --bundle（{NEW_VERSION}）", timeout=600) if gone \
                else self.stop_wait_failed(f"install.sh --bundle（{NEW_VERSION}）", wait)
        finally:
            del self.env["TMPDIR"]
        body = self.parse(proc) or {}
        if proc.returncode == 0 and body.get("ok") is True:
            self.capture_post_migration_config()
        pipx_left = any((HOME / rel / "venvs" / "serialwrap").is_dir() for rel in (".local/share/pipx", ".local/pipx"))
        leftover = sorted(str(p) for p in tmpdir.glob("serialwrap-install.*"))
        self.add(uc.judge_install_sh("install_sh_upgrade", rc=proc.returncode, body=body,
                                     output=proc.stdout + proc.stderr, pipx_venv_left=pipx_left, retired=self.retired,
                                     leftover_tmp=leftover, new_version=NEW_VERSION))
        install = body.get("install") or {}
        start_step = next((s for s in install.get("steps") or [] if s.get("step") == "start_and_verify"), {})
        if (start_step.get("detail") or {}).get("started") is False:
            self.observations.append({"id": "OBS-UPGRADE-NOT-STARTED", "phase": "install_sh_upgrade",
                                      "detail": start_step.get("detail")})
        self._judge_entries_and_config()

    def phase_new_running(self) -> None:
        start = self.start_daemon(f"{NEW_VERSION} start")
        status = self.wait_daemon(version=NEW_VERSION) or {}
        pids = uc.scan_daemon_instances(self.proc_root)
        argv = []
        evidence = {"from_bundle": False, "exe_path": None, "exe_read_method": "unavailable",
                    "exe_read_error": "daemon PID 不存在", "argv_mentions_bundle": False}
        if status.get("pid"):
            try:
                cmdline = (self.proc_root / str(status["pid"]) / "cmdline").read_bytes()
                argv = parse_proc_cmdline(cmdline)
            except OSError:
                argv = []
            evidence = bundle_source_evidence(status["pid"], argv, proc_root=self.proc_root,
                                             expected_version_dir=VERSIONS / NEW_VERSION, daemon_user=USER)
        ok = start.returncode == 0 and status.get("version") == NEW_VERSION and status.get("multi_open") is False \
            and pids == [status.get("pid")] and evidence["from_bundle"]
        self.add(uc.row("new_daemon_started", "PASS" if ok else "FAIL", None if ok else f"{NEW_VERSION} daemon 未正確啟動",
                        start_rc=start.returncode, version=status.get("version"), pid=status.get("pid"),
                        multi_open=status.get("multi_open"), instances=pids, argv=argv[:6], **evidence))
        self._check_supervision("supervision_reconciled", status.get("pid"))
        self.add(uc.judge_state_compatible(self.baseline, self.state_view(), "state_compatible_upgrade"))
        self.add(self.judge_doctor("doctor_green_new", f"{NEW_VERSION} doctor", require_pairing=True,
                                   profile_policy=self.profile_policies["new"]))

    def phase_new_running_system(self) -> None:
        """systemd-system：新 daemon 已由 setup 啟動（不得由 driver 代啟），驗證來源、監管收斂、狀態與 doctor。"""
        status = self.wait_daemon(version=NEW_VERSION) or {}
        pids = uc.scan_daemon_instances(self.proc_root)
        argv = []
        evidence = {"from_bundle": False, "exe_path": None, "exe_read_method": "unavailable",
                    "exe_read_error": "daemon PID 不存在", "argv_mentions_bundle": False}
        if status.get("pid"):
            try:
                cmdline = (self.proc_root / str(status["pid"]) / "cmdline").read_bytes()
                argv = parse_proc_cmdline(cmdline)
            except OSError:
                argv = []
            evidence = bundle_source_evidence(status["pid"], argv, proc_root=self.proc_root,
                                             expected_version_dir=VERSIONS / NEW_VERSION, daemon_user=USER)
        ok = status.get("version") == NEW_VERSION and status.get("multi_open") is False \
            and pids == [status.get("pid")] and evidence["from_bundle"]
        self.add(uc.row("new_daemon_started", "PASS" if ok else "FAIL", None if ok else f"{NEW_VERSION} daemon 未由 setup 正確啟動",
                        started_by="setup", version=status.get("version"), pid=status.get("pid"),
                        multi_open=status.get("multi_open"), instances=pids, argv=argv[:6], **evidence))
        config_text = (CONFIG / "config.yaml").read_text(encoding="utf-8") if (CONFIG / "config.yaml").is_file() else ""
        mode_line = "supervision_mode: systemd-system" in config_text.splitlines()
        systemctl = lambda *a: self.run(["systemctl", *a], label="systemctl " + " ".join(a), timeout=30).stdout.strip()  # noqa: E731
        active = systemctl("is-active", "serialwrap")
        enabled = systemctl("is-enabled", "serialwrap")
        main_pid = systemctl("show", "serialwrap", "-p", "MainPID", "--value")
        dropin_dir = SYSTEM_UNIT_DIR / "serialwrap.service.d"
        dropins = sorted(p.name for p in dropin_dir.glob("*")) if dropin_dir.is_dir() else []
        ok = mode_line and active == "active" and enabled == "enabled" and main_pid == str(status.get("pid")) and not dropins
        self.add(uc.row("supervision_reconciled", "PASS" if ok else "FAIL", None if ok else "systemd-system 監管未依 config 收斂",
                        mode_in_config=mode_line, active=active, enabled=enabled, main_pid=main_pid,
                        daemon_pid=status.get("pid"), dropins=dropins))
        self.add(uc.judge_state_compatible(self.baseline, self.state_view(), "state_compatible_upgrade"))
        self.add(self.judge_doctor("doctor_green_new", f"{NEW_VERSION} doctor", require_pairing=True,
                                   profile_policy=self.profile_policies["new"]))
        self.run(["sudo", "systemctl", "stop", "serialwrap"], label="收尾 sudo systemctl stop")
        self.wait_no_daemon()

    def _check_supervision(self, check_id: str, pid: Any) -> None:
        config_text = (CONFIG / "config.yaml").read_text(encoding="utf-8") if (CONFIG / "config.yaml").is_file() else ""
        mode_line = f"supervision_mode: {self.mode}" in config_text.splitlines()
        active = self.systemctl_user("is-active", "serialwrap").stdout.strip()
        enabled = self.systemctl_user("is-enabled", "serialwrap").stdout.strip()
        main_pid = self.systemctl_user("show", "serialwrap", "-p", "MainPID", "--value").stdout.strip()
        dropins = sorted(p.name for p in (UNIT_DIR / "serialwrap.service.d").glob("*")) \
            if (UNIT_DIR / "serialwrap.service.d").is_dir() else []
        if self.mode == "systemd-user":
            ok = mode_line and active == "active" and enabled == "enabled" and main_pid == str(pid) and not dropins
        else:
            ok = mode_line and active != "active" and enabled != "enabled" and bool(pid)
        self.add(uc.row(check_id, "PASS" if ok else "FAIL", None if ok else "監管模式未依 config 收斂",
                        mode_in_config=mode_line, active=active, enabled=enabled, main_pid=main_pid,
                        daemon_pid=pid, dropins=dropins))

    def phase_rollback_command(self) -> None:
        before = self._site()
        proc = self.sw("setup", "--rollback", label=f"{NEW_VERSION} setup --rollback", timeout=600)
        body = self.parse(proc) or {}
        if proc.returncode == 0 and body.get("ok"):
            # 回滾成功時 CLI、daemon 都必須回到 0.3.2 且設定保留；之後的手動降級照常執行並另行判定
            status = self.wait_daemon(version=OLD_VERSION) or {}
            self.add(uc.judge_rollback_success(
                "rollback_command", cli_version=self.cli_version(), daemon_version=status.get("version"),
                cfg_before=self.cfg_after_migration or self.cfg_before, cfg_after=self.cfg_files(),
                old_version=OLD_VERSION,
            ))
            return
        self.observations.append({"id": "OBS-UPGRADE-ROLLBACK-PIPX", "phase": "rollback_command",
                                  "error_code": body.get("error_code"), "reason": body.get("reason"),
                                  "message": body.get("message")})
        r = uc.judge_refusal("rollback_command", before, self._site(), body, uc.REFUSAL_ROLLBACK_UNAVAILABLE)
        r["detail"]["outcome"] = "refused"
        self.add(r)

    def phase_downgrade(self) -> None:
        """release-0.4.0-plan.md 的手動降級程序：停 daemon → 移除指向版本目錄的入口 → pipx 重新安裝 0.3.2 → setup → 啟動。"""
        stop, wait = self.stop_daemon(f"{NEW_VERSION} daemon stop")
        steps = [stop]
        gone = wait["gone"]
        removed = []
        for name in ENTRY_NAMES:
            path = BIN / name
            if path.is_symlink() and os.readlink(path).startswith(str(VERSIONS) + "/"):
                path.unlink()
                removed.append(name)
        steps.append(self.run(["pipx", "uninstall", "serialwrap"], label="pipx uninstall"))
        steps.append(self.run(["pipx", "install", "--pip-args", "--no-index --find-links=/opt/sw-old", str(self.wheel)],
                              label="pipx install 0.3.2（降級）", timeout=600))
        steps.append(self.sw("setup", self.flag, label="0.3.2 setup（降級）"))
        steps.append(self.start_daemon("0.3.2 start（降級）") if gone else self.stop_wait_failed("0.3.2 start（降級）", wait))
        status = self.wait_daemon(version=OLD_VERSION) or {}
        version = self.cli_version()
        ok = all(p.returncode == 0 for p in steps) and gone and uc.cli_version_identifies(version, OLD_VERSION) \
            and status.get("version") == OLD_VERSION and uc.scan_daemon_instances(self.proc_root) == [status.get("pid")]
        self.add(uc.row("downgrade_manual", "PASS" if ok else "FAIL", None if ok else "手動降級回 0.3.2 失敗",
                        rcs=[p.returncode for p in steps], old_gone=gone, removed_entries=removed,
                        cli_version=version, daemon_version=status.get("version"), entries=self.entries(),
                        stop_wait=wait))
        self.add(uc.judge_files_preserved(
            "config_preserved_downgrade", self.cfg_after_migration or self.cfg_before, self.cfg_files(),
        ))
        self.add(uc.judge_state_compatible(self.baseline, self.state_view(), "state_compatible_downgrade"))
        self.add(self.judge_doctor("doctor_green_downgrade", "0.3.2 doctor（降級）", require_pairing=False,
                                   profile_policy=self.profile_policies["downgrade"]))

    def phase_reupgrade(self) -> None:
        stop, wait = self.stop_daemon("0.3.2 daemon stop（重新升級）")
        gone = wait["gone"]
        proc = self.run([str(self.new_cli), "setup", self.flag], label=f"{NEW_VERSION} setup（重新升級）", timeout=600) if gone \
            else self.stop_wait_failed(f"{NEW_VERSION} setup（重新升級）", wait)
        body = self.parse(proc) or {}
        op = (body.get("install") or body.get("update") or {})
        start = self.start_daemon(f"{NEW_VERSION} start（重新升級）") if gone \
            else self.stop_wait_failed(f"{NEW_VERSION} start（重新升級）", wait)
        status = self.wait_daemon(version=NEW_VERSION) or {}
        version = self.cli_version()
        doctor = self.judge_doctor("reupgrade_doctor", f"{NEW_VERSION} doctor（重新升級）",
                                   require_pairing=True, profile_policy=self.profile_policies["new"])
        ok = stop.returncode == 0 and gone and proc.returncode == 0 and body.get("ok") is True \
            and start.returncode == 0 and status.get("version") == NEW_VERSION \
            and uc.cli_version_identifies(version, NEW_VERSION) and doctor["verdict"] == "PASS"
        if op.get("from_version") not in (None, OLD_VERSION):
            self.observations.append({"id": "OBS-UPGRADE-STALE-CURRENT", "phase": "reupgrade",
                                      "op": op.get("op"), "from_version": op.get("from_version"),
                                      "note": f"手動降級後 current-release.json 仍記 {NEW_VERSION}，重新升級被記為 {NEW_VERSION}→{NEW_VERSION} update"})
        self.add(uc.row("reupgrade", "PASS" if ok else "FAIL", None if ok else "降級後重新升級失敗",
                        setup_rc=proc.returncode, op=op.get("op"), from_version=op.get("from_version"),
                        daemon_version=status.get("version"), cli_version=version, stop_wait=wait,
                        doctor=doctor, doctor_profile_path=str(self.doctor_profile_dir)))
        self.sw("daemon", "stop", label="收尾 daemon stop")
        self.wait_no_daemon()

    def phase_attached_legacy(self) -> None:
        """attached-legacy：0.3.2 daemon 已 attach 假裝置（attached_paths 非空），且 uid 1000 有 `systemd --user` 與
        `(sd-pam)`（fd 目錄不可讀）。先證明掃描確實回 Permission，再斷言 0.4.x 的 setup 能成功切換。"""
        # 假 target 以 swtest 身分常駐（pts 才開得了）；root 在 /dev/serial/by-id 建 symlink（daemon 預設掃描位置）。
        slave_file = HOME / "attached-slave-path"
        self.run(["rm", "-f", str(slave_file)], label="rm slave path")
        self.run(["setsid", "-f", "python3", "/opt/sw-driver/attached_fake_target.py", str(slave_file)],
                 label="啟動 PTY 假 target")
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline and not slave_file.is_file():
            time.sleep(0.2)
        slave = slave_file.read_text(encoding="utf-8").strip() if slave_file.is_file() else ""
        ATTACHED_BY_ID.parent.mkdir(parents=True, exist_ok=True)
        if ATTACHED_BY_ID.is_symlink() or ATTACHED_BY_ID.exists():
            ATTACHED_BY_ID.unlink()
        if slave:
            ATTACHED_BY_ID.symlink_to(slave)
        (CONFIG / "profiles").mkdir(parents=True, exist_ok=True)
        profile = CONFIG / "profiles" / "attached.yaml"
        profile.write_text(ATTACHED_PROFILE, encoding="utf-8")
        subprocess.run(["chown", "-R", f"{USER}:{USER}", str(CONFIG)], check=True)
        self.sw("service", "restart", label="0.3.2 service restart（載入 attached profile）")
        self.wait_daemon(version=OLD_VERSION)
        attached: list[str] = []
        deadline = time.monotonic() + 60.0
        sessions: list[dict[str, Any]] = []
        while time.monotonic() < deadline and not attached:
            sessions = (self.parse(self.sw("session", "list", label="session list（等待 attach）")) or {}).get("sessions") or []
            attached = [s["attached_real_path"] for s in sessions if s.get("attached_real_path")]
            if not attached:
                time.sleep(1.0)
        ok = bool(slave) and bool(attached)
        self.add(uc.row("attached_session_ready", "PASS" if ok else "FAIL",
                        None if ok else "0.3.2 daemon 未 attach 假裝置（attached_real_path 為空）",
                        slave=slave, attached_real_path=attached,
                        sessions=[{k: s.get(k) for k in ("session_id", "state", "attached_real_path")} for s in sessions]))
        probe = self.run(["python3", "-c", SCAN_PROBE, *attached], label="fd 掃描探測（重現 uart_holders_same_uid）")
        scan = self.parse(probe) or {}
        procs = scan.get("procs") or []
        by_name = {p["comm"]: p for p in procs}
        have_user_mgr = any(p["comm"] == "systemd" and "--user" in p["cmdline"] for p in procs)
        have_sd_pam = any(p["comm"] == "(sd-pam)" for p in procs)
        denied = [{k: p[k] for k in ("pid", "comm", "cmdline", "fd_dir_denied", "fd_entries_denied")}
                  for p in procs if p.get("denied")]
        ok = have_user_mgr and have_sd_pam
        self.add(uc.row("user_session_processes", "PASS" if ok else "FAIL",
                        None if ok else "uid 1000 缺 `systemd --user` 或 `(sd-pam)`（真實 user session 行程）",
                        systemd_user=have_user_mgr, sd_pam=have_sd_pam, procs=[p["comm"] + ":" + str(p["pid"]) for p in procs],
                        known=sorted(by_name)))
        # 以行程名稱確認拒絕確實來自 `(sd-pam)`（non-dumpable，fd 目錄讀不到）；`systemd --user` 是否被拒依核心／capability
        # 而異，只記錄不要求。holders 只允許是仍在執行的舊 daemon 本身（它合法持有 slave），不得有其他持有者。
        daemon_pids = set(uc.scan_daemon_instances(self.proc_root))
        holders = scan.get("holders") or []
        ok = scan.get("status") == "Permission" and any(d["comm"] == "(sd-pam)" for d in denied) \
            and bool(holders) and set(holders) <= daemon_pids
        self.add(uc.row("holder_scan_permission", "PASS" if ok else "FAIL",
                        None if ok else "掃描未因 `(sd-pam)` 回 Permission，或 slave 有舊 daemon 以外的持有者",
                        status=scan.get("status"), holders=holders, daemon_pids=sorted(daemon_pids), denied=denied,
                        systemd_user_denied=any(d["comm"] == "systemd" for d in denied), stderr=probe.stderr[-500:]))
        old_ids = {pid: self._start_ticks(pid) for pid in uc.scan_daemon_instances(self.proc_root)}
        t0 = time.monotonic()
        proc = self.run([str(self.new_cli), "setup", *self.setup_args],
                        label="0.4.x setup（舊 daemon 執行中且 attach 裝置）", timeout=900)
        elapsed = time.monotonic() - t0
        body = self.parse(proc) or {}
        status = self.wait_daemon(version=NEW_VERSION, timeout=20.0) if proc.returncode == 0 else None
        alive = [pid for pid, ticks in old_ids.items() if ticks is not None and self._start_ticks(pid) == ticks]
        row = uc.judge_attached_legacy_setup("attached_legacy_setup", setup_rc=proc.returncode, body=body, elapsed_s=elapsed,
                                             status_after=status, old_pids=sorted(old_ids), old_alive_after=alive,
                                             new_version=NEW_VERSION)
        row["detail"]["stdout_tail"] = proc.stdout[-1500:]
        self.add(row)

    def execute(self) -> None:
        self.prepare_user_manager()
        if self.retired:
            # 判定用的 PyYAML 取自 0.3.2 的 wheelhouse；放在 /opt，不進入受測使用者的環境。
            subprocess.run([sys.executable, "-m", "venv", str(JUDGE_VENV)], check=True)
            subprocess.run([str(JUDGE_VENV / "bin" / "python3"), "-m", "pip", "install", "--quiet", "--no-index",
                            f"--find-links={self.wheel.parent}", "PyYAML"], check=True)
        subprocess.run(["chown", "-R", f"{USER}:{USER}", str(HOME)], check=True)
        monitor = threading.Thread(target=self._monitor, daemon=True)
        monitor.start()
        try:
            if self.scenario == "attached-legacy":
                self.phase_old_install()
                self.phase_attached_legacy()
                self.run(["pkill", "-f", "attached_fake_target.py"], label="收尾：停假 target")
                return
            if self.scenario == "install-sh":
                self.phase_old_install()
                self.phase_seed()
                self.phase_install_sh()
                self.phase_new_running()
                self.sw("daemon", "stop", label="收尾 daemon stop")
                self.wait_no_daemon()
                return
            self.phase_old_install()
            self.phase_seed()
            already = self.phase_upgrade_running()
            self.phase_upgrade_after_stop(already)
            if self.mode == "systemd-system":
                self.phase_new_running_system()
                return
            self.phase_new_running()
            self.phase_rollback_command()
            self.phase_downgrade()
            self.phase_reupgrade()
        finally:
            self._stop.set()
            monitor.join(timeout=5)
            self.add(uc.judge_two_reader(self.samples, min_samples=50))


def _sha256(path: pathlib.Path) -> str | None:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None


def select_upgrade_profile_policies(*, mode: str) -> tuple[dict[str, dict[str, Any]], dict[str, Any]]:
    """在升級 phase 前，從受版控矩陣固定各入口政策並留下來源摘要。"""
    if mode not in {"on-demand", "systemd-user", "systemd-system"}:
        raise ValueError(f"不支援的升級驗收模式: {mode!r}")
    new_phase = "materialized" if mode == "systemd-system" else "migrated"
    phases = {"old": "legacy_0_3_2", "new": new_phase, "downgrade": "downgrade"}
    document = uc.load_profile_expectations()
    policies = {key: uc.select_profile_policy(phase) for key, phase in phases.items()}
    raw = uc.PROFILE_EXPECTATIONS_PATH.read_bytes()
    if json.loads(raw.decode("utf-8")) != document:
        raise ValueError("profile expectation policy 在載入與摘要期間改變")
    expected_migration_fields = ["timeout_recovery_keys"] if new_phase == "migrated" else []
    if policies["new"]["phase"] != new_phase \
            or "timeout_recovery_keys" in policies["new"]["expected_missing_fields"].get("prpl-template", []) \
            or policies["new"]["allowed_migration_fields"] != expected_migration_fields:
        raise ValueError("升級完成入口必須選用正確 p290 政策，且不得預期缺少 timeout_recovery_keys")
    if policies["old"]["supported"] or policies["downgrade"]["supported"]:
        raise ValueError("舊版與降級入口不得要求新版 profile_template_fields")
    evidence = {
        "policy_id": document["policy_id"],
        "policy_sha256": hashlib.sha256(raw).hexdigest(),
        "migration_policy_id": document["target_asset"]["migration_policy_id"],
        "selected_phases": phases,
    }
    return policies, evidence


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", required=True, choices=("systemd-user", "on-demand", "systemd-system"))
    parser.add_argument("--wheel", required=True)
    parser.add_argument("--bundle", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--scenario", choices=("upgrade", "install-sh", "attached-legacy"), default="upgrade")
    parser.add_argument("--installer", help="install-sh 情境：容器內 install.sh 路徑")
    parser.add_argument("--bundle-tarball", help="install-sh 情境：新版 release 候選 tarball")
    args = parser.parse_args()
    if args.scenario == "install-sh" and not (args.installer and args.bundle_tarball):
        parser.error("--scenario install-sh 需要 --installer 與 --bundle-tarball")
    if args.scenario == "install-sh" and args.mode == "systemd-system":
        parser.error("--scenario install-sh 不支援 systemd-system（該模式只驗 OD-48 直接 setup 成功路徑）")
    if args.scenario == "attached-legacy" and args.mode != "systemd-user":
        parser.error("--scenario attached-legacy 只支援 systemd-user（需真實 user session 的 systemd --user 與 (sd-pam)）")
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    wheel = pathlib.Path(args.wheel)
    bundle = pathlib.Path(args.bundle)
    manifest_path = bundle / "versions" / NEW_VERSION / "release-manifest.json"
    manifest: dict[str, Any] = {}
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        pass
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    profile_policies, profile_policy_evidence = select_upgrade_profile_policies(mode=args.mode)
    # 於執行 phase 前記錄容器實際載入的來源；只輸出檔名，避免洩露宿主掛載路徑。
    driver_sha256 = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                     for path in (pathlib.Path(__file__), pathlib.Path(uc.__file__))}
    driver = Driver(args.mode, wheel, bundle, out, scenario=args.scenario,
                    installer=pathlib.Path(args.installer) if args.installer else None,
                    bundle_tarball=pathlib.Path(args.bundle_tarball) if args.bundle_tarball else None,
                    profile_policies=profile_policies,
                    profile_policy_evidence=profile_policy_evidence)
    error = None
    try:
        driver.execute()
    except Exception:  # noqa: BLE001 — harness 例外記為證據不足，不得吞成 PASS
        error = traceback.format_exc()
        driver.add(uc.row("driver_exception", "INSUFFICIENT", "容器內 driver 例外", traceback=error[-3000:]))
    report = {
        "schema": "serialwrap.upgrade-report.v1",
        "mode": args.mode,
        "scenario": args.scenario,
        "evidence_layer": "L1.5-docker",
        "producer": "scripts/docker/run-upgrade.sh",
        "driver_sha256": driver_sha256,
        "driver_git_revision": os.environ.get("SW_UPGRADE_DRIVER_REVISION"),
        "profile_expectation_policy": driver.profile_policy_evidence,
        "doctor_profile_evidence": driver.doctor_evidence,
        "candidate_cli_asset_evidence": driver.cli_asset_evidence,
        "old_version": OLD_VERSION,
        "new_version": NEW_VERSION,
        "wheel": wheel.name,
        "wheel_sha256": _sha256(wheel),
        "bundle_manifest_sha256": _sha256(manifest_path),
        "bundle_version": manifest.get("bundle_version"),
        "bundle_git_revision": ((manifest.get("components") or {}).get("cli") or {}).get("git_revision"),
        "image": os.environ.get("SW_UPGRADE_IMAGE"),
        "image_id": os.environ.get("SW_UPGRADE_IMAGE_ID"),
        "started": started,
        "finished": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "checks": driver.rows,
        "observations": driver.observations,
    }
    if args.scenario == "attached-legacy":
        required, report["scope"] = uc.REQUIRED_ATTACHED_LEGACY_CHECKS, "attached_legacy_setup"
    elif args.scenario == "install-sh":
        required, report["scope"] = uc.REQUIRED_INSTALL_SH_CHECKS, "install_sh"
    elif args.mode == "systemd-system":
        required, report["scope"] = uc.REQUIRED_CHECKS_SYSTEMD_SYSTEM, "legacy_direct_setup_success_path"
    else:
        required, report["scope"] = uc.REQUIRED_CHECKS, "full"
    report["verdict"] = uc.overall_verdict(driver.rows, required=required)
    (out / "upgrade-report.json").write_text(json.dumps(report, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                                             encoding="utf-8")
    uid, gid = os.environ.get("SW_HOST_UID"), os.environ.get("SW_HOST_GID")
    if uid and gid:
        for path in [out, *out.rglob("*")]:
            try:
                os.chown(path, int(uid), int(gid))
            except OSError:
                pass
    print(json.dumps({"mode": args.mode, "verdict": report["verdict"],
                      "failed": [r["id"] for r in driver.rows if r["verdict"] != "PASS"]}, ensure_ascii=False))
    return 0 if report["verdict"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
