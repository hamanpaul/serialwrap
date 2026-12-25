#!/usr/bin/env python3
"""容器內 TestPilot 假板協調器（非 root swtest 執行）。

職責：
1. C8 候選與 PATH 防繞過核對（只允許 /opt/sw-bundle/bin 的 serialwrap／serialwrapd）。
2. 啟動兩塊獨立行程假板（fake_board.py）：
   - COM0（prpl，免登入 busybox ash，115200 節流，/dev/serial/by-id/usb-SWFAKE_PRPL_SWFAKE0-if00-port0）
   - COM1（bcm，登入型 BDK + busybox ash，115200 節流，/dev/serial/by-id/usb-SWFAKE_BCM_SWFAKE1-if00-port0）
3. 以候選包的 serialwrapd 啟動隔離 daemon，等兩板 READY 後核對 C8 live subject 與 doctor。
4. 透過真實 testpilot-core 1.0.0 CLI 執行請求分片的 regression／realhw 案例，收集報告與逐支觀測，
   寫出 /out/container-results-<分片>.json（帶入口腳本給的 run_id）；結束時確實停掉 daemon 與假板。
   任何一步失敗都仍寫出子報告。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import secrets
import shutil
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import yaml

REPO_ROOT = Path("/opt/serialwrap")
for _p in (str(REPO_ROOT / "regression"), str(REPO_ROOT / "reliability"), str(REPO_ROOT)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from scripts.docker import testpilot_report as tp_rep  # noqa: E402
from sw_core import release_manifest as sw_manifest  # noqa: E402

BUNDLE_DIR = Path("/opt/sw-bundle")
CLI_BIN = BUNDLE_DIR / "bin" / "serialwrap"
DAEMON_BIN = BUNDLE_DIR / "bin" / "serialwrapd"
TP_BIN = Path("/opt/tp-venv/bin/testpilot")
TP_PY = Path("/opt/tp-venv/bin/python")
OUT_DIR = Path("/out")
RUN_ROOT = Path("/tmp/sw-tp")
BY_ID_DIR = Path("/dev/serial/by-id")

BOARD0_BY_ID_NAME = "usb-SWFAKE_PRPL_SWFAKE0-if00-port0"
BOARD1_BY_ID_NAME = "usb-SWFAKE_BCM_SWFAKE1-if00-port0"
BOARD0_SERIAL = "SWFAKE0"
BOARD1_SERIAL = "SWFAKE1"
BRCM_USER = "swfakeadmin"


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _resolve_bundle_profiles(bundle_dir: Path) -> tuple[Path, dict[str, str], list[str]]:
    """優先從候選安裝包讀取 profiles/default.yaml，並與 manifest.components.assets.profiles_sha256 比對（V053-767220f-10）。"""
    candidates = [
        ("bundle:py", bundle_dir / "py" / "sw_core" / "assets" / "profiles"),
        ("bundle:assets", bundle_dir / "assets" / "profiles"),
        ("repo:fallback", REPO_ROOT / "sw_core" / "assets" / "profiles"),
    ]
    chosen_source = ""
    chosen_dir: Path | None = None
    for src_label, cand_dir in candidates:
        if (cand_dir / "default.yaml").is_file():
            chosen_source = src_label
            chosen_dir = cand_dir
            break
    if chosen_dir is None:
        return (
            REPO_ROOT / "sw_core" / "assets" / "profiles" / "default.yaml",
            {"profiles_source": "missing", "profiles_tree_sha256": "", "default_yaml_sha256": ""},
            ["找不到出貨 profiles/default.yaml"],
        )

    default_yaml = chosen_dir / "default.yaml"
    tree_sha = sw_manifest.tree_sha256(str(chosen_dir))
    default_sha = _sha256_file(default_yaml)
    meta = {
        "profiles_source": chosen_source,
        "profiles_tree_sha256": tree_sha,
        "default_yaml_sha256": default_sha,
    }
    errors: list[str] = []
    manifest_path = bundle_dir / "release-manifest.json"
    declared: Any = None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        declared = tp_rep.declared_profiles_sha256(manifest)
    except (OSError, ValueError):
        declared = None
    # V053-87074e6-1：候選必須宣告 64 碼小寫十六進位的 profiles 摘要；缺漏本身就是錯，不再當作「沒有基準可比」。
    if not tp_rep.is_sha256_hex(declared):
        errors.append(tp_rep.PROFILES_SHA_MISSING_MSG)
    elif str(declared) != tree_sha:
        errors.append(
            f"容器載入之 profiles 樹摘要（{tree_sha[:16]}，來源 {chosen_source}）"
            f"與候選 manifest 的 assets.profiles_sha256（{str(declared)[:16]}）不符"
        )
    return default_yaml, meta, errors


def _prepare_bundle_tools(work: Path, bundle_dir: Path) -> tuple[Path | None, str]:
    """若候選安裝包內含 minicom 工具腳本，優先建立 wrapper 置於 PATH 前段（V053-767220f-10）。"""
    tools_dir = bundle_dir / "py" / "sw_core" / "assets" / "tools"
    mapping = {
        "serialwrap-minicom": "minicom_router.sh",
        "serialwrap-minicom-broker": "minicom-broker.sh",
        "serialwrap-minicom-raw": "minicom-raw.sh",
    }
    if not all((tools_dir / fname).is_file() for fname in mapping.values()):
        return None, "image:/opt/sw-tools"
    bin_dir = work / "sw-tools"
    bin_dir.mkdir(parents=True, exist_ok=True)
    for link_name, fname in mapping.items():
        dst = bin_dir / link_name
        src = tools_dir / fname
        if dst.exists() or dst.is_symlink():
            dst.unlink()
        dst.symlink_to(src)
    return bin_dir, "bundle:py"


def _build_env(work: Path, *, tools_bin: Path | None = None) -> dict[str, str]:
    user_home = Path("/var/lib/swtest")
    xdg_config = user_home / ".config"
    xdg_state = user_home / ".local" / "state"
    xdg_data = user_home / ".local" / "share"
    sw_config = xdg_config / "serialwrap"
    sw_profiles = sw_config / "profiles"
    sw_state = xdg_state / "serialwrap"
    sw_wal = sw_state / "wal"
    sw_run = work / "run"
    sw_bypath = work / "bypath"
    sw_events = work / "events.d"
    sw_events_rt = work / "events-rt"
    sw_blog = user_home / "b-log"
    tmux_tmp = work / "tmux"

    for d in (
        user_home, xdg_config, xdg_state, xdg_data,
        sw_config, sw_profiles, sw_state, sw_wal,
        sw_run, sw_bypath, sw_events, sw_events_rt, sw_blog, tmux_tmp,
    ):
        d.mkdir(parents=True, exist_ok=True)
    os.chmod(tmux_tmp, 0o700)

    path_parts = [str(BUNDLE_DIR / "bin")]
    if tools_bin is not None:
        path_parts.append(str(tools_bin))
    path_parts.extend([
        "/opt/sw-tools",
        "/opt/tp-venv/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ])

    env = {
        "PATH": ":".join(path_parts),
        "HOME": str(user_home),
        "USER": "swtest",
        "LOGNAME": "swtest",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "XDG_CONFIG_HOME": str(xdg_config),
        "XDG_STATE_HOME": str(xdg_state),
        "XDG_DATA_HOME": str(xdg_data),
        "TMUX_TMPDIR": str(tmux_tmp),
        "BLOG_DIR": str(sw_blog),
        "SERIALWRAP_BIN": str(CLI_BIN),
        "SERIALWRAP_CLI_EXE": str(CLI_BIN),
        "SERIALWRAP_DAEMON_EXE": str(DAEMON_BIN),
        "SERIALWRAP_CONFIG_DIR": str(sw_config),
        "SERIALWRAP_PROFILE_DIR": str(sw_profiles),
        "SERIALWRAP_STATE_DIR": str(sw_state),
        "SERIALWRAP_WAL_DIR": str(sw_wal),
        "SERIALWRAP_RUN_DIR": str(sw_run),
        "SERIALWRAP_BY_ID_DIR": str(BY_ID_DIR),
        "SERIALWRAP_BY_PATH_DIR": str(sw_bypath),
        "SERIALWRAP_LOG_DIR": str(sw_blog),
        "SERIALWRAP_EVENTS_DIR": str(sw_events),
        "SERIALWRAP_EVENTS_RUNTIME_DIR": str(sw_events_rt),
        "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONUNBUFFERED": "1",
    }
    return env


def _write_configs(
    env: dict[str, str], brcm_pass: str, *, default_yaml: Path
) -> tuple[Path, Path]:
    """寫出隔離 config.yaml、profiles/default.yaml（沿用候選包出貨 template）與 brcm.env（0600）。"""
    sw_config = Path(env["SERIALWRAP_CONFIG_DIR"])
    sw_profiles = Path(env["SERIALWRAP_PROFILE_DIR"])
    sock_path = Path(env["SERIALWRAP_RUN_DIR"]) / "serialwrapd.sock"
    wal_dir = Path(env["SERIALWRAP_WAL_DIR"])

    # brcm 假板帳密只存於容器內 0600 檔案，不印出、不寫進報告。
    brcm_env_path = sw_profiles / "brcm.env"
    brcm_env_path.write_text(f"BRCM_USER={BRCM_USER}\nBRCM_PASS={brcm_pass}\n", encoding="utf-8")
    brcm_env_path.chmod(0o600)

    shipped = yaml.safe_load(default_yaml.read_text(encoding="utf-8"))
    profiles_doc = dict(shipped or {})
    profiles_doc["targets"] = [
        {
            "act_no": 1,
            "com": "COM0",
            "alias": "fake-prpl",
            "profile": "prpl-template",
            "device_by_id": str(BY_ID_DIR / BOARD0_BY_ID_NAME),
        },
        {
            "act_no": 2,
            "com": "COM1",
            "alias": "fake-bcm",
            "profile": "brcm-template",
            "device_by_id": str(BY_ID_DIR / BOARD1_BY_ID_NAME),
        },
    ]
    (sw_profiles / "default.yaml").write_text(
        yaml.safe_dump(profiles_doc, allow_unicode=True, sort_keys=False), encoding="utf-8"
    )

    cfg_doc = {
        "supervision_mode": "on-demand",
        "socket_path": str(sock_path),
        "wal_dir": str(wal_dir),
    }
    (sw_config / "config.yaml").write_text(
        yaml.safe_dump(cfg_doc, allow_unicode=True, sort_keys=False), encoding="utf-8"
    )
    return sock_path, brcm_env_path


def _start_fake_boards(
    work: Path, brcm_pass: str, *, cpr_query: str = "strip"
) -> tuple[list[subprocess.Popen], list[Path]]:
    pw_file = work / "brcm-secret.txt"
    pw_file.write_text(brcm_pass + "\n", encoding="utf-8")
    pw_file.chmod(0o600)

    ready0 = work / "board0-ready.json"
    ready1 = work / "board1-ready.json"
    log0 = (work / "board0.log").open("wb")
    log1 = (work / "board1.log").open("wb")
    ctrl0 = work / "board0-noise.ctrl"
    ctrl1 = work / "board1-noise.ctrl"

    cmd0 = [
        str(TP_PY),
        str(REPO_ROOT / "scripts" / "docker" / "fake_board.py"),
        "--by-id-link", str(BY_ID_DIR / BOARD0_BY_ID_NAME),
        "--mode", "shell",
        "--baud", "115200",
        "--ps1", "root@prplOS:$PWD# ",
        "--home-dir", str(work / "dut-home-0"),
        "--noise-control", str(ctrl0),
        "--ready-file", str(ready0),
        "--cpr-query", cpr_query,
    ]
    cmd1 = [
        str(TP_PY),
        str(REPO_ROOT / "scripts" / "docker" / "fake_board.py"),
        "--by-id-link", str(BY_ID_DIR / BOARD1_BY_ID_NAME),
        "--mode", "login",
        "--baud", "115200",
        "--ps1", "root@brcm:$PWD# ",
        "--home-dir", str(work / "dut-home-1"),
        "--hostname", "none",
        "--username", BRCM_USER,
        "--password-file", str(pw_file),
        "--reset-on-hangup",
        "--noise-control", str(ctrl1),
        "--ready-file", str(ready1),
        "--cpr-query", cpr_query,
    ]
    p0 = subprocess.Popen(cmd0, stdin=subprocess.DEVNULL, stdout=log0, stderr=subprocess.STDOUT, start_new_session=True)
    p1 = subprocess.Popen(cmd1, stdin=subprocess.DEVNULL, stdout=log1, stderr=subprocess.STDOUT, start_new_session=True)
    setattr(p0, "_sw_log", log0)
    setattr(p1, "_sw_log", log1)

    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        if ready0.is_file() and ready1.is_file():
            if (BY_ID_DIR / BOARD0_BY_ID_NAME).is_symlink() and (BY_ID_DIR / BOARD1_BY_ID_NAME).is_symlink():
                return [p0, p1], [pw_file]
        if p0.poll() is not None or p1.poll() is not None:
            raise RuntimeError(f"假板提前結束：p0={p0.poll()} p1={p1.poll()}")
        time.sleep(0.1)
    raise TimeoutError("兩塊假板未於 20 秒內建立 /dev/serial/by-id 連結")


def _stop_procs(procs: list[subprocess.Popen]) -> None:
    for p in procs:
        if p.poll() is None:
            try:
                os.killpg(p.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    for p in procs:
        try:
            p.wait(timeout=5.0)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                p.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                pass
        fh = getattr(p, "_sw_log", None)
        if fh is not None:
            fh.close()


def _cli_json(env: dict[str, str], sock_path: Path, *args: str, timeout: float = 30.0) -> dict[str, Any]:
    cp = subprocess.run(
        [str(CLI_BIN), "--endpoint", str(sock_path), *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    out = (cp.stdout or "").strip()
    try:
        data = json.loads(out) if out else {}
    except json.JSONDecodeError:
        data = {"_raw": out}
    data["_rc"] = cp.returncode
    data["_stderr"] = (cp.stderr or "").strip()
    return data


def _start_daemon_and_wait(env: dict[str, str], sock_path: Path, work: Path) -> subprocess.Popen:
    dlog = (work / "serialwrapd.log").open("ab")
    proc = subprocess.Popen(
        [str(DAEMON_BIN), "--socket", str(sock_path)],
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=dlog,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    setattr(proc, "_sw_log", dlog)

    deadline = time.monotonic() + 90.0
    last_list: dict[str, Any] = {}
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"serialwrapd 提前退出（rc={proc.returncode}）")
        st = _cli_json(env, sock_path, "daemon", "status", timeout=10.0)
        if st.get("ok") and st.get("running"):
            last_list = _cli_json(env, sock_path, "session", "list", timeout=10.0)
            sessions = last_list.get("sessions") or []
            ready = {s.get("com") for s in sessions if s.get("state") == "READY"}
            if {"COM0", "COM1"} <= ready:
                return proc
        time.sleep(0.5)
    raise TimeoutError(f"COM0／COM1 未於 90 秒內 READY；最後 session list={last_list!r}")


def _write_testbeds(work: Path, sock_path: Path) -> tuple[Path, Path]:
    lock_path = work / "bench.lock"
    reg_tb = work / "regression-testbed.yaml"
    reg_doc = {
        "serialwrap_exe": str(CLI_BIN),
        "endpoint": str(sock_path),
        "candidate_bundle": str(BUNDLE_DIR),
        "bench_lock_path": str(lock_path),
        "human_frontend": "tmux",
        "cross_os_probe_argv": [],
        "allow_destructive": True,
        "tmux_prefix": "swtp-reg",
        "boards": [
            {"com": "COM0", "alias": "fake-prpl", "serial": BOARD0_SERIAL, "platform": "prpl"},
            {"com": "COM1", "alias": "fake-bcm", "serial": BOARD1_SERIAL, "platform": "bcm"},
        ],
        "timeouts": {
            "ready_wait_s": 120,
            "boot_wait_s": 120,
            "cmd_timeout_s": 15,
            "wal_oracle_s": 10.0,
        },
    }
    reg_tb.write_text(yaml.safe_dump(reg_doc, allow_unicode=True, sort_keys=False), encoding="utf-8")

    rel_tb = work / "reliability-testbed.yaml"
    rel_doc = {
        "testbed": {
            "name": "container-fake-boards",
            "devices": {
                "DUT0": {
                    "selector": "COM0",
                    "alias": "fake-prpl",
                    "serial": BOARD0_SERIAL,
                    "platform": "prpl",
                    "device_by_id": str(BY_ID_DIR / BOARD0_BY_ID_NAME),
                },
                "DUT1": {
                    "selector": "COM1",
                    "alias": "fake-bcm",
                    "serial": BOARD1_SERIAL,
                    "platform": "bcm",
                    "device_by_id": str(BY_ID_DIR / BOARD1_BY_ID_NAME),
                },
            },
            "serialwrap_reliability": {
                "serialwrap_exe": str(CLI_BIN),
                "endpoint": str(sock_path),
                "candidate_bundle": str(BUNDLE_DIR),
                "bench_lock_path": str(lock_path),
                "human_frontend": "tmux",
                "usbipd_exe": "",
                "win_serialwrap_exe": "",
                "cross_os_probe_argv": [],
                "tmux_prefix": "swtp-rel",
                "timeouts": {
                    "ready_wait_s": 120,
                    "reboot_wait_s": 120,
                    "human_active_window_s": 60,
                    "wal_oracle_s": 10.0,
                },
                "longrun": {
                    "duration": "45s",
                    "snapshot_interval_s": 10,
                    "agent_workers": 2,
                },
            },
        }
    }
    rel_tb.write_text(yaml.safe_dump(rel_doc, allow_unicode=True, sort_keys=False), encoding="utf-8")
    return reg_tb, rel_tb


def _parse_plugin_report(report_json: Path) -> tuple[list[dict[str, Any]], str]:
    """解析 plugin report.json，回傳 (逐支觀測, plugin overall)。

    V053-767220f-9：容器環境是固定的，只接受 ``CONTAINER_UNSUPPORTED_REASONS`` 明確列出的案例
    作為 ``ENV_UNSUPPORTED``；其餘案例被 plugin 排除（例如映像少了 tmux）一律改判 FAIL，不得混充 PASS。
    """
    data = json.loads(report_json.read_text(encoding="utf-8"))
    overall = str(data.get("overall") or data.get("run_status") or "").strip().upper()
    obs: list[dict[str, Any]] = []
    for row in data.get("results") or []:
        verdict = str(row.get("verdict") or "").upper()
        status = verdict if verdict in ("PASS", "FAIL", "SKIP") else "FAIL"
        obs.append({
            "id": str(row.get("id") or ""),
            "status": status,
            "category": str(row.get("category") or ""),
            "reason_code": str(row.get("reason_code") or ""),
            "reason": str(row.get("reason") or ""),
            "duration_s": float(row.get("duration_s") or 0.0),
        })
    for row in data.get("excluded") or []:
        cid = str(row.get("id") or "")
        kind = str(row.get("kind") or "")
        if kind == "env_unsupported" and cid in tp_rep.CONTAINER_UNSUPPORTED_REASONS:
            obs.append({
                "id": cid,
                "status": "ENV_UNSUPPORTED",
                "category": "environment",
                "reason_code": str(row.get("reason_code") or "env_unsupported"),
                "reason": str(row.get("reason") or "環境不支援"),
                "duration_s": 0.0,
            })
        elif kind == "env_unsupported":
            obs.append({
                "id": cid,
                "status": "FAIL",
                "category": "environment",
                "reason_code": "unexpected_env_unsupported",
                "reason": f"固定容器映像不應缺能力（{row.get('reason_code') or 'env_unsupported'}）：{row.get('reason') or ''}",
                "duration_s": 0.0,
            })
        else:
            obs.append({
                "id": cid,
                "status": "FAIL",
                "category": "configuration",
                "reason_code": str(row.get("reason_code") or "unexpected_exclusion"),
                "reason": str(row.get("reason") or f"未預期排除（kind={kind}）"),
                "duration_s": 0.0,
            })
    return obs, overall


def _is_excluded_special(mode: int) -> bool:
    """只排除已辨認的 symlink、Unix socket、裝置節點與 FIFO（V053-dab4b0c-4）。"""
    return (
        stat.S_ISLNK(mode)
        or stat.S_ISSOCK(mode)
        or stat.S_ISCHR(mode)
        or stat.S_ISBLK(mode)
        or stat.S_ISFIFO(mode)
    )


def _copy_report_tree(src: Path, dst: Path) -> list[str]:
    """複製報告樹內一般檔與目錄，回傳帶相對路徑的錯誤清單（空清單表示完整匯出）。

    只排除已辨認的 symlink、Unix socket、裝置節點與 FIFO；一般檔或目錄的走訪、stat、建立或複製錯誤
    一律帶相對路徑記入回傳清單，由呼叫端併入 ``runner_errors`` 令整場彙整 FAIL（V053-dab4b0c-4／T1）。
    """
    errors: list[str] = []

    def _rel_str(p: Path) -> str:
        try:
            return p.relative_to(src).as_posix()
        except ValueError:
            return str(p)

    def _on_walk_error(exc: OSError) -> None:
        bad = Path(exc.filename) if exc.filename else src
        errors.append(f"證據目錄走訪失敗（{_rel_str(bad)}）：{type(exc).__name__}: {exc}")

    for root, dirs, files in os.walk(src, followlinks=False, onerror=_on_walk_error):
        root_path = Path(root)
        rel = root_path.relative_to(src)
        target_dir = dst / rel
        try:
            target_dir.mkdir(parents=True, exist_ok=True)
        except OSError as exc:
            errors.append(f"證據目錄建立失敗（{rel.as_posix()}）：{type(exc).__name__}: {exc}")
            dirs[:] = []
            continue

        kept_dirs: list[str] = []
        for dname in dirs:
            dpath = root_path / dname
            try:
                dst_st = os.lstat(dpath)
            except OSError as exc:
                errors.append(f"證據子目錄狀態讀取失敗（{_rel_str(dpath)}）：{type(exc).__name__}: {exc}")
                continue
            if _is_excluded_special(dst_st.st_mode):
                continue
            if stat.S_ISDIR(dst_st.st_mode):
                kept_dirs.append(dname)
            else:
                errors.append(f"證據項目型別非預期（{_rel_str(dpath)}，mode={oct(dst_st.st_mode)}）")
        dirs[:] = kept_dirs

        for fname in files:
            src_f = root_path / fname
            rel_f = _rel_str(src_f)
            try:
                st = os.lstat(src_f)
            except OSError as exc:
                errors.append(f"證據檔案狀態讀取失敗（{rel_f}）：{type(exc).__name__}: {exc}")
                continue
            if _is_excluded_special(st.st_mode):
                continue
            if not stat.S_ISREG(st.st_mode):
                errors.append(f"證據項目型別非預期（{rel_f}，mode={oct(st.st_mode)}）")
                continue
            try:
                shutil.copy2(src_f, target_dir / fname)
            except OSError as exc:
                errors.append(f"證據檔案複製失敗（{rel_f}）：{type(exc).__name__}: {exc}")

    return errors


def _run_plugin_cases(
    *,
    plugin_name: str,
    report_subdir: str,
    case_ids: list[str],
    env: dict[str, str],
    work: Path,
    raw_out: Path,
) -> tuple[list[dict[str, Any]], int, list[str]]:
    """透過真實 testpilot CLI 執行指定 plugin 案例，回傳 (逐支觀測, CLI 結束碼, 執行器完整性錯誤)。"""
    raw_out.mkdir(parents=True, exist_ok=True)
    if not case_ids:
        return [], 0, []

    report_root = Path(env["HOME"]) / "b-log" / report_subdir
    report_root.mkdir(parents=True, exist_ok=True)
    before = {p.resolve() for p in report_root.glob("tp-*/report.json")}

    tp_root = work / f"tp-root-{plugin_name}"
    tp_root.mkdir(parents=True, exist_ok=True)
    argv = [str(TP_BIN), "--root", str(tp_root), "run", plugin_name]
    for cid in case_ids:
        argv.extend(["--case", cid])

    print(f"[container] 執行 {plugin_name}（{len(case_ids)} 案）", flush=True)
    cp = subprocess.run(argv, cwd=str(work), env=env, capture_output=True, text=True, check=False)
    (raw_out / "cli-stdout.log").write_text(cp.stdout or "", encoding="utf-8")
    (raw_out / "cli-stderr.log").write_text(cp.stderr or "", encoding="utf-8")

    after = sorted(p for p in report_root.glob("tp-*/report.json") if p.resolve() not in before)
    if len(after) != 1:
        return (
            [],
            int(cp.returncode) or 3,
            [f"{plugin_name} 未產出唯一報告（found={len(after)}, cli_rc={cp.returncode}）"],
        )

    rep_dir = after[0].parent
    dst_dir = raw_out / "plugin-report"
    if dst_dir.exists():
        shutil.rmtree(dst_dir)
    copy_errs = _copy_report_tree(rep_dir, dst_dir)
    errs: list[str] = list(copy_errs)
    exported_report = dst_dir / "report.json"
    if not exported_report.is_file():
        errs.append(f"{plugin_name} 匯出報告缺少 report.json（未完成匯出，拒絕改讀容器原檔）")
        return [], int(cp.returncode) or 3, errs
    try:
        obs, rep_overall = _parse_plugin_report(exported_report)
    except (OSError, ValueError) as exc:
        errs.append(f"{plugin_name} 匯出報告 report.json 無法解析：{type(exc).__name__}: {exc}")
        return [], int(cp.returncode) or 3, errs
    has_bad_row = any(o.get("status") in ("FAIL", "SKIP") for o in obs)
    if (int(cp.returncode) != 0 or (rep_overall and rep_overall != "PASS")) and not has_bad_row:
        errs.append(
            f"{plugin_name} 整體未通過（cli_rc={cp.returncode}, report_overall={rep_overall or '-'}），"
            "但逐列皆無 FAIL／SKIP"
        )
    return obs, int(cp.returncode), errs


# ---------------------------------------------------------------- 雙前端一致性（issue 431，F1～F4）

# 起點指紋只取這些穩定欄位（不含 pid、時間戳、計數），避免把正常的行程差異當成起點差異。
_FP_SESSION_KEYS = ("com", "state", "alias", "platform", "device_by_id", "profile")


def _file_sha_or_none(path: Path) -> str | None:
    try:
        return _sha256_file(path)
    except OSError:
        return None


def _start_fingerprint(env: dict[str, str], sock_path: Path) -> dict[str, Any]:
    """兩次執行起點的指紋：daemon 版本、兩板 session 的穩定欄位、設定檔雜湊與兩條 by-id 連結是否存在。"""
    sessions = _cli_json(env, sock_path, "session", "list", timeout=20.0).get("sessions") or []
    status = _cli_json(env, sock_path, "daemon", "status", timeout=20.0)
    cfg_dir = Path(env["SERIALWRAP_CONFIG_DIR"])
    prof_dir = Path(env["SERIALWRAP_PROFILE_DIR"])
    return {
        "daemon_running": bool(status.get("ok") and status.get("running")),
        "daemon_version": str(status.get("version") or ""),
        "sessions": sorted(
            ({key: s.get(key) for key in _FP_SESSION_KEYS} for s in sessions if isinstance(s, dict)),
            key=lambda row: str(row.get("com") or ""),
        ),
        "config_sha256": _file_sha_or_none(cfg_dir / "config.yaml"),
        "profiles_default_sha256": _file_sha_or_none(prof_dir / "default.yaml"),
        "brcm_env_sha256": _file_sha_or_none(prof_dir / "brcm.env"),
        "by_id_links": [
            (BY_ID_DIR / name).is_symlink() for name in (BOARD0_BY_ID_NAME, BOARD1_BY_ID_NAME)
        ],
    }


def _fingerprint_problems(baseline: dict[str, Any], current: dict[str, Any]) -> list[str]:
    problems = [
        f"起點指紋 {key} 不同：基準={baseline.get(key)!r}、恢復後={current.get(key)!r}"
        for key in sorted(set(baseline) | set(current))
        if baseline.get(key) != current.get(key)
    ]
    not_ready = [s.get("com") for s in current.get("sessions") or [] if s.get("state") != "READY"]
    if not_ready:
        problems.append(f"恢復後 session 未 READY：{', '.join(str(c) for c in not_ready)}")
    return problems


def _wipe_dir_contents(path: Path) -> None:
    if not path.is_dir():
        return
    for child in path.iterdir():
        if child.is_dir() and not child.is_symlink():
            shutil.rmtree(child, ignore_errors=True)
        else:
            child.unlink(missing_ok=True)


def _remove_tree_strict(path: Path) -> list[str]:
    """移除整個目錄樹；只容忍「本來就不存在」，其他刪除錯誤與刪後仍在都回報（不使用 ignore_errors）。"""
    if not os.path.lexists(path):
        return []
    try:
        if path.is_dir() and not path.is_symlink():
            shutil.rmtree(path)
        else:
            path.unlink()
    except FileNotFoundError:
        pass
    except OSError as exc:
        return [f"無法移除 {path}：{type(exc).__name__}: {exc}"]
    if os.path.lexists(path):
        return [f"移除後 {path} 仍存在"]
    return []


def _list_tmux_sessions(env: dict[str, str]) -> tuple[list[str], str | None]:
    """以 plugin 實際使用的環境（TMUX_TMPDIR）列出 tmux session；回傳（名稱, 無法確認的原因）。

    沒有 tmux 執行檔、或該 socket 下沒有 server，皆代表沒有任何 session；其他失敗一律視為無法確認。
    """
    try:
        cp = subprocess.run(
            ["tmux", "ls", "-F", "#{session_name}"], env=env, capture_output=True, text=True, timeout=15, check=False
        )
    except FileNotFoundError:
        return [], None
    except (OSError, subprocess.SubprocessError) as exc:
        return [], f"tmux ls 無法執行：{type(exc).__name__}: {exc}"
    if cp.returncode == 0:
        return [ln.strip() for ln in (cp.stdout or "").splitlines() if ln.strip()], None
    err = (cp.stderr or "").strip()
    # tmux 3.x 的實際訊息：殘留 socket 為「no server running on <路徑>」、socket 不存在為「error connecting to <路徑>
    # (No such file or directory)」。同樣以 error connecting to 開頭的 Permission denied 等代表看不到，不得當成沒有。
    if err.startswith("no server running on ") or (
        err.startswith("error connecting to ") and err.endswith("(No such file or directory)")
    ):
        return [], None
    return [], f"tmux ls 失敗（rc={cp.returncode}）：{err or '(無訊息)'}"


def _sweep_tmux_checked(env: dict[str, str], prefix: str) -> list[str]:
    """清掉 plugin 的 tmux server 內 ``<prefix>-`` 開頭的 session，再列舉確認；回傳問題清單（空＝乾淨）。"""
    names, why = _list_tmux_sessions(env)
    if why:
        return [why]
    for name in names:
        if name.startswith(f"{prefix}-"):
            try:
                subprocess.run(["tmux", "kill-session", "-t", name], env=env, capture_output=True,
                               text=True, timeout=15, check=False)
            except (OSError, subprocess.SubprocessError):
                pass
    names, why = _list_tmux_sessions(env)
    if why:
        return [why]
    left = [n for n in names if n.startswith(f"{prefix}-")]
    return [f"殘留 tmux session 清不掉：{'、'.join(left)}"] if left else []


def _leftovers(paths: list[Path]) -> list[str]:
    return [str(p) for p in paths if p.is_dir() and any(p.iterdir())]


def _bench_lock_held(lock_path: Path) -> bool:
    """bench 鎖是否仍被某行程持有（沒有鎖檔視為未持有）。"""
    if not lock_path.exists():
        return False
    import fcntl  # noqa: PLC0415 - 只有 Linux 容器會走到；延遲匯入使 Windows 仍可載入本模組的純邏輯

    try:
        fd = os.open(lock_path, os.O_RDWR)
    except OSError:
        return True
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return True
        fcntl.flock(fd, fcntl.LOCK_UN)
        return False
    finally:
        os.close(fd)


class _Stack:
    """容器內的一組假板＋daemon 行程；重置時整組換新。"""

    def __init__(self) -> None:
        self.board_procs: list[subprocess.Popen] = []
        self.daemon_proc: subprocess.Popen | None = None
        self.secret_files: list[Path] = []

    def stop(self, env: dict[str, str] | None, sock_path: Path | None) -> None:
        # 先透過 CLI daemon stop 停現有行程（p1-rst-daemon 之類可能已換 PID），再收尾我們啟動的行程。
        if env is not None and sock_path is not None:
            try:
                _cli_json(env, sock_path, "daemon", "stop", timeout=15.0)
            except Exception:  # noqa: BLE001
                pass
        if self.daemon_proc is not None:
            _stop_procs([self.daemon_proc])
            self.daemon_proc = None
        _stop_procs(self.board_procs)
        self.board_procs = []
        for sf in self.secret_files:
            try:
                sf.unlink(missing_ok=True)
            except OSError:
                pass
        self.secret_files = []


def _reset_stack(
    stack: _Stack,
    *,
    env: dict[str, str],
    sock_path: Path,
    work: Path,
    brcm_pass: str,
    cpr_query: str,
    baseline: dict[str, Any],
) -> list[str]:
    """把假板與 daemon 整組換新到與基準相同的起點（F2）；回傳問題清單，空清單表示已恢復並核對指紋相同。

    做法：停 daemon 與假板、掃除 tmux、清空 daemon 狀態／WAL／執行目錄與兩板的家目錄與雜訊控制檔，
    再以同一份設定檔重新啟動；tmux 以 plugin 同一個 TMUX_TMPDIR 列舉、清理後再確認；
    任何一步做不到、殘留未清、bench 鎖仍被持有、或重啟後指紋與基準不同都回傳問題。
    """
    problems: list[str] = []
    try:
        stack.stop(env, sock_path)
        problems.extend(_sweep_tmux_checked(env, "swtp-rel"))
        state_dirs = [
            Path(env["SERIALWRAP_STATE_DIR"]),
            Path(env["SERIALWRAP_RUN_DIR"]),
            Path(env["SERIALWRAP_EVENTS_DIR"]),
            Path(env["SERIALWRAP_EVENTS_RUNTIME_DIR"]),
            Path(env["SERIALWRAP_BY_PATH_DIR"]),
        ]
        for d in state_dirs:
            _wipe_dir_contents(d)
        for name in ("dut-home-0", "dut-home-1"):
            problems.extend(_remove_tree_strict(work / name))
        for name in ("board0-ready.json", "board1-ready.json", "board0-noise.ctrl", "board1-noise.ctrl"):
            (work / name).unlink(missing_ok=True)
        for link in (BOARD0_BY_ID_NAME, BOARD1_BY_ID_NAME):
            try:
                (BY_ID_DIR / link).unlink(missing_ok=True)
            except OSError as exc:
                problems.append(f"無法移除舊 by-id 連結 {link}：{exc}")
        left = _leftovers(state_dirs)
        if left:
            problems.append("重置後仍有殘留狀態目錄：" + "、".join(left))
        if _bench_lock_held(work / "bench.lock"):
            problems.append("bench 鎖仍被某行程持有，無法視為相同起點")
        if problems:
            return problems
        Path(env["SERIALWRAP_WAL_DIR"]).mkdir(parents=True, exist_ok=True)
        stack.board_procs, stack.secret_files = _start_fake_boards(work, brcm_pass, cpr_query=cpr_query)
        stack.daemon_proc = _start_daemon_and_wait(env, sock_path, work)
        problems.extend(_fingerprint_problems(baseline, _start_fingerprint(env, sock_path)))
    except Exception as exc:  # noqa: BLE001 - 恢復不了就是失敗，不得略過比較
        problems.append(f"恢復起點失敗：{type(exc).__name__}: {exc}")
    return problems


def _phase_from_plugin(
    *, obs: list[dict[str, Any]], errs: list[str], report_json: Path
) -> dict[str, Any]:
    """plugin 一次執行 → 階段結果（逐支觀測、錯誤、比對列、報告 meta）。"""
    rows: list[dict[str, Any]] | None = None
    meta: dict[str, Any] | None = None
    errors = list(errs)
    if report_json.is_file():
        try:
            doc = json.loads(report_json.read_text(encoding="utf-8"))
            rows = tp_rep.plugin_frontend_rows(doc)
            meta = dict(doc.get("meta") or {})
        except (OSError, ValueError) as exc:
            errors.append(f"plugin 報告無法解析：{type(exc).__name__}: {exc}")
    else:
        errors.append(f"plugin 沒有匯出可比對的報告（{report_json.name}）")
    return {"observations": obs, "errors": errors, "rows": rows, "meta": meta}


def _standalone_observations(rows: list[dict[str, Any]], durations: dict[str, float]) -> list[dict[str, Any]]:
    """standalone 結果 → 彙整用逐支觀測；規則與 plugin 路徑相同（容器環境固定，未列名的環境不支援一律 FAIL）。"""
    obs: list[dict[str, Any]] = []
    for row in rows:
        status = row["status"]
        item = {
            "id": row["id"], "status": status, "category": row["category"],
            "reason_code": row["reason_code"], "reason": row["reason"],
            "duration_s": durations.get(row["id"], 0.0),
        }
        if status == "ENV_UNSUPPORTED" and row["id"] not in tp_rep.CONTAINER_UNSUPPORTED_REASONS:
            item.update(status="FAIL", category="environment", reason_code="unexpected_env_unsupported",
                        reason=f"固定容器映像不應缺能力（{row['reason_code']}）：{row['reason']}")
        elif status not in ("PASS", "FAIL", "SKIP", "ENV_UNSUPPORTED"):
            item["status"] = "FAIL"
        obs.append(item)
    return obs


def _write_standalone_config(rel_tb: Path, dest: Path) -> tuple[Path, str, str]:
    """由 plugin 用的同一份 testbed 導出 standalone 的 config.json；回傳（路徑, 設定雜湊, 長跑時長字串）。

    兩邊用同一個 ``testbed_to_cfg`` 正規化，standalone 只是把它存成 JSON 交給 ``--config``。
    """
    from serialwrap_reliability.testbed_loader import testbed_to_cfg  # noqa: PLC0415

    cfg = testbed_to_cfg(yaml.safe_load(rel_tb.read_text(encoding="utf-8")) or {})
    cfg = {k: v for k, v in cfg.items() if not str(k).startswith("_")}
    text = json.dumps(cfg, ensure_ascii=False, sort_keys=True, indent=1)
    dest.write_text(text + "\n", encoding="utf-8")
    digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
    return dest, digest, f"{int(cfg.get('duration_s') or 0)}s"


def _run_standalone_cases(
    *,
    case_ids: list[str],
    env: dict[str, str],
    work: Path,
    raw_out: Path,
    cfg_json: Path,
    duration: str,
    catalog: list[dict[str, Any]],
) -> dict[str, Any]:
    """以 ``python3 -m realhw --tier p0,p1`` 執行指定案例（其餘 P0＋P1 案例以 --skip 排除）。"""
    raw_out.mkdir(parents=True, exist_ok=True)
    wanted = set(case_ids)
    skip = [
        str(item["id"]) for item in catalog
        if item.get("plugin") == "serialwrap_reliability"
        and str(item.get("group")) in tp_rep.FRONTEND_TIERS and str(item["id"]) not in wanted
    ]
    report_dir = raw_out / "standalone-report"
    if report_dir.exists():
        shutil.rmtree(report_dir)
    argv = [str(TP_PY), "-m", "realhw", "--tier", "p0,p1", "--config", str(cfg_json),
            "--duration", duration, "--report-dir", str(report_dir)]
    if skip:
        argv += ["--skip", ",".join(skip)]
    run_env = dict(env)
    run_env["PYTHONPATH"] = str(REPO_ROOT)
    print(f"[container] 執行 standalone realhw（{len(case_ids)} 案）", flush=True)
    cp = subprocess.run(argv, cwd=str(work), env=run_env, capture_output=True, text=True, check=False)
    (raw_out / "cli-stdout.log").write_text(cp.stdout or "", encoding="utf-8")
    (raw_out / "cli-stderr.log").write_text(cp.stderr or "", encoding="utf-8")
    report_json = report_dir / "report.json"
    errors: list[str] = []
    if not report_json.is_file():
        errors.append(f"standalone realhw 未產出 report.json（rc={cp.returncode}，可能是 preflight 拒跑）")
        return {"observations": [], "errors": errors, "rows": None, "meta": None}
    try:
        doc = json.loads(report_json.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        errors.append(f"standalone report.json 無法解析：{type(exc).__name__}: {exc}")
        return {"observations": [], "errors": errors, "rows": None, "meta": None}
    requires_by_id = {str(i["id"]): list(i.get("requires") or []) for i in catalog}
    rows = tp_rep.standalone_frontend_rows(doc, requires_by_id=requires_by_id)
    # 結束碼必須與逐列結果相符（0＝無 FAIL、1＝有 FAIL）；JSON 已寫出但行程非零／被訊號終止仍不得放行。
    rc = int(cp.returncode)
    has_fail = any(r["status"] == "FAIL" for r in rows)
    if rc < 0:
        errors.append(f"standalone realhw 被訊號 {-rc} 終止（結束碼 {rc}），報告可能不完整")
    elif rc not in (0, 1):
        errors.append(f"standalone realhw 結束碼 {rc} 不是 0／1（逐列 FAIL={has_fail}），不得視為通過")
    elif (rc == 1) != has_fail:
        errors.append(f"standalone realhw 結束碼 {rc} 與逐列結果不符（逐列{'有' if has_fail else '無'} FAIL）")
    durations = {str(r.get("id")): float(r.get("duration_s") or 0.0) for r in doc.get("results") or []}
    return {
        "observations": _standalone_observations(rows, durations),
        "errors": errors, "rows": rows, "meta": dict(doc.get("meta") or {}),
    }


def _orchestrate_frontends(
    *,
    frontend: str,
    rel_runnable: list[str],
    compare_ids: list[str],
    static_rows: list[dict[str, Any]],
    run_plugin: Any,
    run_standalone: Any,
    reset_start_state: Any,
) -> tuple[list[dict[str, Any]], list[str], dict[str, Any] | None]:
    """依 ``--frontend`` 安排 realhw 分片的執行順序，回傳（逐支觀測, 錯誤, 前端文件）。

    - ``plugin``：整批交給 plugin 一次執行（既有行為，不產生前端文件）。
    - ``both``：P0＋P1 非破壞性案例先交 plugin、整組換新到相同起點、再交 standalone，兩邊結果逐案比對（F3）；
      起點恢復不了就不比對、整體失敗（F2）。其餘案例在第二次換新後由 plugin 執行。
    - ``standalone``：上述案例只交 standalone，其餘仍由 plugin 執行。
    靜態環境不支援的案例（容器本來就不執行）兩邊套用同一條規則，原樣列入比對與數量。
    """
    if frontend == "plugin":
        phase = run_plugin(list(rel_runnable), "all")
        return list(phase["observations"]), list(phase["errors"]), None

    compare_set = set(compare_ids)
    run_ids = [i for i in rel_runnable if i in compare_set]
    rest = [i for i in rel_runnable if i not in compare_set]
    observations: list[dict[str, Any]] = []
    errors: list[str] = []
    fdoc: dict[str, Any] = {
        "requested": frontend, "compare_ids": list(compare_ids), "comparison": None, "start_state": None,
    }
    if not run_ids:
        errors.append(f"--frontend {frontend} 沒有可實際執行的 P0＋P1 非破壞性案例（全為容器環境不支援或不在範圍內）")
        if frontend == "both":
            fdoc["comparison"] = {"compared": False, "consistent": False, "counts": {}, "cases": [],
                                  "problems": [errors[-1]]}
        return observations, errors, fdoc

    if frontend == "both":
        plug = run_plugin(run_ids, "frontend-plugin")
        observations.extend(plug["observations"])
        errors.extend(plug["errors"])
        problems = reset_start_state("between-frontends")
        if problems:
            msg = "無法把假板與 session 恢復到相同起點，未進行雙前端比對：" + "；".join(problems)
            errors.append(msg)
            fdoc["comparison"] = {"compared": False, "consistent": False, "counts": {}, "cases": [], "problems": problems}
            fdoc["start_state"] = {"equal": False, "note": "；".join(problems)}
            return observations, errors, fdoc
        std = run_standalone(run_ids, "frontend-standalone")
        errors.extend(std["errors"])
        plugin_rows = list(plug["rows"] or []) + [dict(r) for r in static_rows]
        std_rows = list(std["rows"] or []) + [dict(r) for r in static_rows]
        identity = tp_rep.frontend_identity_problems(plug["meta"], std["meta"])
        cmp = tp_rep.compare_frontends(list(compare_ids), plugin_rows, std_rows, extra_problems=identity)
        cmp["requested"] = "both"
        fdoc["comparison"] = cmp
        fdoc["start_state"] = {
            "equal": True,
            "note": "兩次執行之間整組換新假板與 daemon、清空狀態並核對指紋與基準相同",
        }
        errors.extend(f"雙前端比對不一致：{p}" for p in cmp["problems"])
    else:
        std = run_standalone(run_ids, "frontend-standalone")
        observations.extend(std["observations"])
        errors.extend(std["errors"])

    if rest:
        problems = reset_start_state("before-rest")
        if problems:
            errors.append("無法恢復起點，其餘案例未執行：" + "；".join(problems))
        else:
            tail = run_plugin(rest, "rest")
            observations.extend(tail["observations"])
            errors.extend(tail["errors"])
    return observations, errors, fdoc


def _write_sub_report(
    *,
    shard: str,
    run_id: str,
    subject: dict[str, Any],
    assets: dict[str, Any],
    candidate_errors: list[str],
    runner_errors: list[str],
    observations: list[dict[str, Any]],
    elapsed_s: float,
    frontend: dict[str, Any] | None = None,
) -> None:
    """寫出本分片的子報告；帶 run_id，彙整端據此拒收不屬於本次執行的殘留檔。"""
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    doc: dict[str, Any] = {
        "run_id": run_id,
        "shard": shard,
        "subject": subject,
        "assets": assets,
        "candidate_errors": candidate_errors,
        "runner_errors": runner_errors,
        "observations": observations,
        "elapsed_s": round(elapsed_s, 2),
    }
    if frontend is not None:
        # 非預設前端才帶；彙整端據此核對要求的前端與逐案比對（預設 plugin 的子報告格式不變）。
        doc["frontend"] = frontend
    (OUT_DIR / f"container-results-{shard}.json").write_text(
        json.dumps(doc, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="容器內假板 TestPilot 執行器")
    parser.add_argument("--suite", required=True, choices=("regression", "realhw", "rm-topo", "all"))
    parser.add_argument("--case", action="append", default=[])
    parser.add_argument("--shard", required=True, choices=tp_rep.SHARD_ORDER, help="本容器負責的分片")
    parser.add_argument("--run-id", required=True, help="入口腳本產生的執行代號，原樣寫進子報告")
    parser.add_argument(
        "--cpr-query",
        choices=("strip", "pass"),
        default="strip",
        help="假板是否濾掉 ash 的游標位置查詢（預設 strip；pass 用於重現 BC-27 已知限制 c）",
    )
    parser.add_argument(
        "--frontend",
        choices=tp_rep.FRONTENDS,
        default="plugin",
        help="realhw 案例的執行前端：plugin（預設，行為不變）、standalone（python3 -m realhw）、"
        "both（P0＋P1 非破壞性案例兩邊各跑一次並逐案比對；只適用 realhw）",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)

    t0 = time.monotonic()
    stack = _Stack()
    frontend_doc: dict[str, Any] | None = None
    observations: list[dict[str, Any]] = []
    subject_doc: dict[str, Any] = {}
    assets_doc: dict[str, Any] = {}
    candidate_errors: list[str] = []
    runner_errors: list[str] = []
    env: dict[str, str] | None = None
    sock_path: Path | None = None
    rc = 1

    # 任何一步丟例外（含建立目錄、寫設定）都必須留下帶 run_id 的子報告，不能讓彙整端只看到「缺檔」。
    try:
        work = RUN_ROOT / "work"
        work.mkdir(parents=True, exist_ok=True)
        tools_bin, tools_source = _prepare_bundle_tools(work, BUNDLE_DIR)
        env = _build_env(work, tools_bin=tools_bin)

        # 1. C8 PATH 防繞過與 bundle／profiles 資產核對
        candidate_errors.extend(tp_rep.check_path_only_bundle_binaries(BUNDLE_DIR, env_path=env["PATH"]))
        try:
            tp_rep.verify_bundle_dir(BUNDLE_DIR)
        except ValueError as exc:
            candidate_errors.append(str(exc))

        default_yaml, prof_meta, prof_errs = _resolve_bundle_profiles(BUNDLE_DIR)
        assets_doc = {**prof_meta, "tools_source": tools_source}
        candidate_errors.extend(prof_errs)

        if candidate_errors:
            print("C8 候選核對失敗：" + "；".join(candidate_errors), file=sys.stderr)
            rc = 2
            return rc

        catalog = tp_rep.discover_case_catalog()
        scope = tp_rep.select_catalog_scope(catalog, suite=args.suite, requested_cases=args.case or None)
        frontend_errs = tp_rep.frontend_arg_errors(args.frontend, args.suite, scope)
        if frontend_errs:
            runner_errors.extend(frontend_errs)
            rc = 2
            return rc
        container_scope = [item for item in scope if tp_rep.shard_of(item) == args.shard]

        brcm_pass = secrets.token_hex(12)
        sock_path, _brcm_env = _write_configs(env, brcm_pass, default_yaml=default_yaml)
        reg_tb, rel_tb = _write_testbeds(work, sock_path)

        stack.board_procs, stack.secret_files = _start_fake_boards(work, brcm_pass, cpr_query=args.cpr_query)
        stack.daemon_proc = _start_daemon_and_wait(env, sock_path, work)

        # 2. C8 live daemon 與 CLI 身分核對（T2：每個分片各自實測 CLI 與 daemon 雜湊）
        from realhw import subject as rhw_subject  # noqa: PLC0415

        daemon_status = _cli_json(env, sock_path, "daemon", "status")
        subject_doc, refusals, _live = rhw_subject.inspect(
            {"candidate_bundle": str(BUNDLE_DIR), "serialwrap_exe": str(CLI_BIN)},
            str(CLI_BIN),
            daemon_status,
        )
        try:
            subject_doc["cli_sha256"] = _sha256_file(CLI_BIN)
        except OSError as exc:
            subject_doc["cli_sha256"] = None
            candidate_errors.append(f"容器內 CLI 無法量測雜湊：{type(exc).__name__}: {exc}")
        candidate_errors.extend(refusals)
        candidate_errors.extend(tp_rep.verify_live_subject(subject_doc, BUNDLE_DIR, require_cli_sha=True))
        candidate_errors[:] = list(dict.fromkeys(candidate_errors))

        doctor_doc = _cli_json(env, sock_path, "doctor")
        (OUT_DIR / f"doctor-{args.shard}.json").write_text(
            json.dumps(doctor_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )

        if candidate_errors:
            print("C8 live daemon 核對拒跑：" + "；".join(candidate_errors), file=sys.stderr)
            rc = 2
            return rc

        # 3. 切分可跑案例 vs 容器環境不支援案例
        reg_runnable: list[str] = []
        rel_runnable: list[str] = []
        static_unsupported: dict[str, dict[str, Any]] = {}
        for item in container_scope:
            cid = item["id"]
            if cid in tp_rep.CONTAINER_UNSUPPORTED_REASONS:
                rc_code, reason = tp_rep.CONTAINER_UNSUPPORTED_REASONS[cid]
                observations.append({
                    "id": cid,
                    "status": "ENV_UNSUPPORTED",
                    "category": "environment",
                    "reason_code": rc_code,
                    "reason": reason,
                    "duration_s": 0.0,
                })
                static_unsupported[cid] = observations[-1]
            elif item["suite"] == "regression":
                reg_runnable.append(cid)
            elif item["suite"] == "realhw":
                rel_runnable.append(cid)

        raw_root = OUT_DIR / f"raw-{args.shard}"

        # 4. 執行 regression plugin
        if reg_runnable:
            reg_env = dict(env)
            reg_env["SW_STAGE3_TESTBED"] = str(reg_tb)
            reg_env.pop("SW_RELIABILITY_TESTBED", None)
            reg_obs, _rc, reg_errs = _run_plugin_cases(
                plugin_name="serialwrap_regression",
                report_subdir="regression-reports",
                case_ids=reg_runnable,
                env=reg_env,
                work=work,
                raw_out=raw_root / "regression",
            )
            observations.extend(reg_obs)
            runner_errors.extend(reg_errs)

        # 5. 執行 reliability（先確認兩板回 READY）；--frontend 決定 plugin／standalone／兩邊各跑一次
        if rel_runnable:
            def _ensure_ready() -> None:
                for com in ("COM0", "COM1"):
                    sess = next(
                        (s for s in (_cli_json(env, sock_path, "session", "list").get("sessions") or []) if s.get("com") == com),
                        {},
                    )
                    if sess.get("state") != "READY":
                        _cli_json(env, sock_path, "session", "recover", "--selector", com, timeout=60.0)

            rel_env = dict(env)
            rel_env["SW_RELIABILITY_TESTBED"] = str(rel_tb)
            rel_env.pop("SW_STAGE3_TESTBED", None)

            def _run_plugin(ids: list[str], label: str) -> dict[str, Any]:
                _ensure_ready()
                sub = "realhw" if label == "all" else f"realhw-{label}"
                raw_out = raw_root / sub
                obs_p, _rc, errs_p = _run_plugin_cases(
                    plugin_name="serialwrap_reliability",
                    report_subdir="realhw-reports",
                    case_ids=ids,
                    env=rel_env,
                    work=work,
                    raw_out=raw_out,
                )
                return _phase_from_plugin(obs=obs_p, errs=errs_p, report_json=raw_out / "plugin-report" / "report.json")

            cfg_json: Path | None = None
            cfg_duration = ""
            cfg_sha = ""
            if args.frontend != "plugin":
                cfg_json, cfg_sha, cfg_duration = _write_standalone_config(rel_tb, work / "standalone-config.json")

            def _run_standalone(ids: list[str], label: str) -> dict[str, Any]:
                _ensure_ready()
                return _run_standalone_cases(
                    case_ids=ids, env=rel_env, work=work, raw_out=raw_root / f"realhw-{label}",
                    cfg_json=cfg_json, duration=cfg_duration, catalog=catalog,
                )

            baseline_fp: dict[str, Any] = {}
            if args.frontend != "plugin":
                baseline_fp = _start_fingerprint(env, sock_path)
                bad = [s.get("com") for s in baseline_fp["sessions"] if s.get("state") != "READY"]
                if bad:
                    raise RuntimeError(f"基準起點未 READY：{bad}")

            def _reset(label: str) -> list[str]:
                return _reset_stack(
                    stack, env=env, sock_path=sock_path, work=work, brcm_pass=brcm_pass,
                    cpr_query=args.cpr_query, baseline=baseline_fp,
                )

            compare_ids = [str(i["id"]) for i in tp_rep.frontend_scope(container_scope)]
            rel_obs, rel_errs, frontend_doc = _orchestrate_frontends(
                frontend=args.frontend,
                rel_runnable=rel_runnable,
                compare_ids=compare_ids,
                static_rows=[
                    {"id": cid, "status": o["status"], "category": o["category"],
                     "reason_code": o["reason_code"], "reason": o["reason"]}
                    for cid, o in static_unsupported.items() if cid in compare_ids
                ],
                run_plugin=_run_plugin,
                run_standalone=_run_standalone,
                reset_start_state=_reset,
            )
            if frontend_doc is not None:
                frontend_doc["config_sha256"] = cfg_sha
                frontend_doc["baseline_fingerprint"] = baseline_fp
            observations.extend(rel_obs)
            runner_errors.extend(rel_errs)

        rc = 1 if runner_errors else 0
        return rc
    except Exception as exc:  # noqa: BLE001 - 執行器自身的任何失敗都要寫進子報告
        runner_errors.append(f"{type(exc).__name__}: {exc}")
        print(f"容器執行器失敗：{type(exc).__name__}: {exc}", file=sys.stderr)
        rc = 3
        return rc
    finally:
        # 停 daemon（注意 p1-rst-daemon 可能已重啟換 PID，先透過 CLI daemon stop 停止現有行程）
        stack.stop(env, sock_path)
        _write_sub_report(
            shard=args.shard,
            run_id=args.run_id,
            subject=subject_doc,
            assets=assets_doc,
            candidate_errors=candidate_errors,
            runner_errors=runner_errors,
            observations=observations,
            elapsed_s=time.monotonic() - t0,
            frontend=(
                frontend_doc
                if frontend_doc is not None
                else ({"requested": args.frontend, "comparison": None} if args.frontend != "plugin" else None)
            ),
        )


if __name__ == "__main__":
    raise SystemExit(main())
