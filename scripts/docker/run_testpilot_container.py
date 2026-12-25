#!/usr/bin/env python3
"""容器內 TestPilot 假板協調器（非 root swtest 執行）。

職責：
1. C8 候選與 PATH 防繞過核對（只允許 /opt/sw-bundle/bin 的 serialwrap／serialwrapd）。
2. 啟動兩塊獨立行程假板（fake_board.py）：
   - COM0（prpl，免登入 busybox ash，115200 節流，/dev/serial/by-id/usb-SWFAKE_PRPL_SWFAKE0-if00-port0）
   - COM1（bcm，登入型 BDK + busybox ash，115200 節流，/dev/serial/by-id/usb-SWFAKE_BCM_SWFAKE1-if00-port0）
3. 以候選包的 serialwrapd 啟動隔離 daemon，等兩板 READY 後核對 C8 live subject 與 doctor。
4. 透過真實 testpilot-core 1.0.0 CLI 執行請求的 regression／realhw 案例，收集報告與逐支觀測，
   寫出 /out/container-results.json；結束時確實停掉 daemon 與假板。
"""
from __future__ import annotations

import argparse
import json
import os
import secrets
import shutil
import signal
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


def _build_env(work: Path) -> dict[str, str]:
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

    env = {
        "PATH": f"{BUNDLE_DIR / 'bin'}:/opt/sw-tools:/opt/tp-venv/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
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


def _write_configs(env: dict[str, str], brcm_pass: str) -> tuple[Path, Path]:
    """寫出隔離 config.yaml、profiles/default.yaml（沿用出貨 template）與 brcm.env（0600）。"""
    sw_config = Path(env["SERIALWRAP_CONFIG_DIR"])
    sw_profiles = Path(env["SERIALWRAP_PROFILE_DIR"])
    sock_path = Path(env["SERIALWRAP_RUN_DIR"]) / "serialwrapd.sock"
    wal_dir = Path(env["SERIALWRAP_WAL_DIR"])

    # brcm 假板帳密只存於容器內 0600 檔案，不印出、不寫進報告。
    brcm_env_path = sw_profiles / "brcm.env"
    brcm_env_path.write_text(f"BRCM_USER={BRCM_USER}\nBRCM_PASS={brcm_pass}\n", encoding="utf-8")
    brcm_env_path.chmod(0o600)

    shipped = yaml.safe_load((REPO_ROOT / "sw_core" / "assets" / "profiles" / "default.yaml").read_text(encoding="utf-8"))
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


def _start_fake_boards(work: Path, brcm_pass: str) -> tuple[list[subprocess.Popen], list[Path]]:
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


def _parse_plugin_report(report_json: Path) -> list[dict[str, Any]]:
    data = json.loads(report_json.read_text(encoding="utf-8"))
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
        kind = str(row.get("kind") or "")
        if kind == "env_unsupported":
            obs.append({
                "id": str(row.get("id") or ""),
                "status": "ENV_UNSUPPORTED",
                "category": "environment",
                "reason_code": str(row.get("reason_code") or "env_unsupported"),
                "reason": str(row.get("reason") or "環境不支援"),
                "duration_s": 0.0,
            })
        else:
            obs.append({
                "id": str(row.get("id") or ""),
                "status": "FAIL",
                "category": "configuration",
                "reason_code": str(row.get("reason_code") or "unexpected_exclusion"),
                "reason": str(row.get("reason") or f"未預期排除（kind={kind}）"),
                "duration_s": 0.0,
            })
    return obs


def _run_plugin_cases(
    *,
    plugin_name: str,
    report_subdir: str,
    case_ids: list[str],
    env: dict[str, str],
    work: Path,
    raw_out: Path,
) -> tuple[list[dict[str, Any]], int]:
    """透過真實 testpilot CLI 執行指定 plugin 案例，回傳逐支觀測與 CLI 結束碼。"""
    raw_out.mkdir(parents=True, exist_ok=True)
    if not case_ids:
        return [], 0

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
        # 沒產出唯一報告（例如 preflight 拒跑）：不偽造結果，直接讓上層彙整以缺漏＋錯誤攔下。
        return [], int(cp.returncode) or 3

    rep_dir = after[0].parent
    dst_dir = raw_out / "plugin-report"
    if dst_dir.exists():
        shutil.rmtree(dst_dir)
    shutil.copytree(rep_dir, dst_dir, symlinks=False)
    return _parse_plugin_report(after[0]), int(cp.returncode)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="容器內假板 TestPilot 執行器")
    parser.add_argument("--suite", required=True, choices=("regression", "realhw", "rm-topo", "all"))
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args(argv)

    t0 = time.monotonic()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    work = RUN_ROOT / "work"
    work.mkdir(parents=True, exist_ok=True)
    env = _build_env(work)

    # 1. C8 PATH 防繞過核對（任何非候選包 CLI／daemon 存在於 PATH 即拒跑）
    path_errors = tp_rep.check_path_only_bundle_binaries(BUNDLE_DIR, env_path=env["PATH"])
    try:
        tp_rep.verify_bundle_dir(BUNDLE_DIR)
    except ValueError as exc:
        path_errors.append(str(exc))

    catalog = tp_rep.discover_case_catalog()
    scope = tp_rep.select_catalog_scope(catalog, suite=args.suite, requested_cases=args.case or None)
    container_scope = [item for item in scope if item["suite"] in ("regression", "realhw")]

    if path_errors:
        (OUT_DIR / "container-results.json").write_text(
            json.dumps(
                {
                    "subject": {},
                    "candidate_errors": path_errors,
                    "observations": [],
                    "elapsed_s": round(time.monotonic() - t0, 2),
                },
                ensure_ascii=False,
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        print("C8 候選核對失敗：" + "；".join(path_errors), file=sys.stderr)
        return 2

    brcm_pass = secrets.token_hex(12)
    sock_path, _brcm_env = _write_configs(env, brcm_pass)
    reg_tb, rel_tb = _write_testbeds(work, sock_path)

    board_procs: list[subprocess.Popen] = []
    daemon_proc: subprocess.Popen | None = None
    secret_files: list[Path] = []
    observations: list[dict[str, Any]] = []
    subject_doc: dict[str, Any] = {}
    candidate_errors: list[str] = []

    try:
        board_procs, secret_files = _start_fake_boards(work, brcm_pass)
        daemon_proc = _start_daemon_and_wait(env, sock_path, work)

        # 2. C8 live daemon 身分核對
        from realhw import subject as rhw_subject  # noqa: PLC0415

        daemon_status = _cli_json(env, sock_path, "daemon", "status")
        subject_doc, refusals, _live = rhw_subject.inspect(
            {"candidate_bundle": str(BUNDLE_DIR), "serialwrap_exe": str(CLI_BIN)},
            str(CLI_BIN),
            daemon_status,
        )
        candidate_errors.extend(refusals)
        candidate_errors.extend(tp_rep.verify_live_subject(subject_doc, BUNDLE_DIR))
        candidate_errors = list(dict.fromkeys(candidate_errors))

        doctor_doc = _cli_json(env, sock_path, "doctor")
        (OUT_DIR / "doctor.json").write_text(
            json.dumps(doctor_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )

        if candidate_errors:
            print("C8 live daemon 核對拒跑：" + "；".join(candidate_errors), file=sys.stderr)
            return 2

        # 3. 切分可跑案例 vs 容器環境不支援案例
        reg_runnable: list[str] = []
        rel_runnable: list[str] = []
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
            elif item["suite"] == "regression":
                reg_runnable.append(cid)
            elif item["suite"] == "realhw":
                rel_runnable.append(cid)

        # 4. 執行 regression plugin
        if reg_runnable:
            reg_env = dict(env)
            reg_env["SW_STAGE3_TESTBED"] = str(reg_tb)
            reg_env.pop("SW_RELIABILITY_TESTBED", None)
            reg_obs, _rc = _run_plugin_cases(
                plugin_name="serialwrap_regression",
                report_subdir="regression-reports",
                case_ids=reg_runnable,
                env=reg_env,
                work=work,
                raw_out=OUT_DIR / "raw-regression",
            )
            observations.extend(reg_obs)

        # 5. 執行 reliability plugin（先確認兩板回 READY）
        if rel_runnable:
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
            rel_obs, _rc = _run_plugin_cases(
                plugin_name="serialwrap_reliability",
                report_subdir="realhw-reports",
                case_ids=rel_runnable,
                env=rel_env,
                work=work,
                raw_out=OUT_DIR / "raw-realhw",
            )
            observations.extend(rel_obs)

        return 0
    finally:
        # 停 daemon（注意 p1-rst-daemon 可能已重啟換 PID，先透過 CLI daemon stop 停止現有行程）
        try:
            _cli_json(env, sock_path, "daemon", "stop", timeout=15.0)
        except Exception:
            pass
        if daemon_proc is not None:
            _stop_procs([daemon_proc])
        _stop_procs(board_procs)
        for sf in secret_files:
            try:
                sf.unlink(missing_ok=True)
            except OSError:
                pass
        (OUT_DIR / "container-results.json").write_text(
            json.dumps(
                {
                    "subject": subject_doc,
                    "candidate_errors": candidate_errors,
                    "observations": observations,
                    "elapsed_s": round(time.monotonic() - t0, 2),
                },
                ensure_ascii=False,
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )


if __name__ == "__main__":
    raise SystemExit(main())
