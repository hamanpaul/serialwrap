"""量測沙箱的隔離規則（純函式）：環境變數、路徑守衛、殘留行程掃描。

所有量測都在 `/tmp/sw.*` 底下；HOME、XDG_*、全部 SERIALWRAP_*_DIR 指到沙箱，
PATH 去掉 /mnt/*，並用假的 systemctl／loginctl／sudo／journalctl 擋掉真實服務管理。
"""
from __future__ import annotations

import os
import posixpath
from pathlib import Path, PurePosixPath
from typing import Iterable

SANDBOX_PARENT = "/tmp"
SANDBOX_PREFIX = "sw."

SUBDIRS = ("h", "run", "st", "cfg", "wal", "log", "id", "path", "ev", "ev/run", "prof", "xr", "xc", "xs", "xd",
           "xk", "stub", "data", "install", "tmp")
STUB_TOOLS = ("systemctl", "loginctl", "sudo", "journalctl")
BASE_PATH = ("/usr/local/bin", "/usr/bin", "/bin")


def is_sandbox_root(root: Path | str) -> bool:
    """沙箱根目錄必須在 /tmp/sw.<名稱> 底下（可含子目錄，供同一個 worker 內的多個子沙箱使用）。"""
    parts = PurePosixPath(str(root)).parts  # 沙箱只存在於 POSIX；判斷用字面路徑，不隨執行平台改變
    return (".." not in parts and len(parts) >= 3 and parts[0] == "/" and "/" + parts[1] == SANDBOX_PARENT
            and parts[2].startswith(SANDBOX_PREFIX) and len(parts[2]) > len(SANDBOX_PREFIX))


def build_env(root: Path | str) -> dict[str, str]:
    """從空字典建立環境，不繼承任何外層變數（含 SERIALWRAP_*）。"""
    r = str(root)
    path_dirs = [f"{r}/stub", *(p for p in BASE_PATH if not p.startswith("/mnt"))]
    return {
        "PATH": ":".join(path_dirs), "HOME": f"{r}/h", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "TMPDIR": f"{r}/tmp",
        "XDG_RUNTIME_DIR": f"{r}/xr", "XDG_CONFIG_HOME": f"{r}/xc", "XDG_STATE_HOME": f"{r}/xs",
        "XDG_DATA_HOME": f"{r}/xd", "XDG_CACHE_HOME": f"{r}/xk",
        "SERIALWRAP_RUN_DIR": f"{r}/run", "SERIALWRAP_STATE_DIR": f"{r}/st", "SERIALWRAP_CONFIG_DIR": f"{r}/cfg",
        "SERIALWRAP_WAL_DIR": f"{r}/wal", "SERIALWRAP_LOG_DIR": f"{r}/log", "SERIALWRAP_DATA_DIR": f"{r}/data",
        "SERIALWRAP_BY_ID_DIR": f"{r}/id", "SERIALWRAP_BY_PATH_DIR": f"{r}/path",
        "SERIALWRAP_EVENTS_DIR": f"{r}/ev", "SERIALWRAP_EVENTS_RUNTIME_DIR": f"{r}/ev/run",
        "SERIALWRAP_INSTALL_ROOT": f"{r}/install", "SERIALWRAP_PROFILE_DIR": f"{r}/prof",
    }


def canonical(path: Path | str, *, posix: bool = os.name == "posix") -> str:
    """守衛用的正規路徑：POSIX 解開符號連結；沙箱不存在於其他平台，只整理字面，避免被加上磁碟機代號。"""
    return str(Path(path).resolve()) if posix else posixpath.normpath(Path(path).as_posix())


def assert_inside(root: Path | str, env: dict[str, str], extra_paths: Iterable[str] = ()) -> None:
    """守衛：任何路徑型變數、socket 或額外路徑不在沙箱底下就拒跑。"""
    r = canonical(root).rstrip("/") + "/"
    if not is_sandbox_root(canonical(root)):
        raise RuntimeError("沙箱解析後路徑越界")
    required = build_env(root)
    if not required.keys() <= env.keys():
        raise RuntimeError("沙箱缺少必要環境變數")
    if not is_sandbox_root(root):
        raise RuntimeError(f"沙箱根目錄必須是 {SANDBOX_PARENT}/{SANDBOX_PREFIX}*：{root}")
    for k, v in env.items():
        if k == "PATH":
            segments = v.split(":")
            if segments[0] != r + "stub":
                raise RuntimeError("PATH 第一段必須是沙箱的 stub 目錄")
            for seg in segments:
                if seg in BASE_PATH:
                    continue
                if not seg or not (canonical(seg) + "/").startswith(r):
                    raise RuntimeError("PATH 只能包含沙箱目錄與標準系統目錄")
        elif k.startswith(("SERIALWRAP_", "XDG_")) or k in ("HOME", "TMPDIR"):
            if not (canonical(v) + "/").startswith(r):
                raise RuntimeError(f"{k}={v} 不在沙箱 {root} 底下，拒絕執行")
    for p in extra_paths:
        if not (canonical(p) + "/").startswith(r):
            raise RuntimeError(f"{p} 不在沙箱 {root} 底下，拒絕執行")


def make_sandbox(root: Path | str) -> dict[str, str]:
    """建立目錄與假服務管理指令，回傳環境。"""
    rootp = Path(root)
    if not is_sandbox_root(rootp):
        raise RuntimeError(f"沙箱根目錄必須是 {SANDBOX_PARENT}/{SANDBOX_PREFIX}*：{root}")
    # 在建立目錄或覆寫替身前檢查，不能等寫入後才發現 symlink 越界。
    assert_inside(rootp, build_env(rootp), [str(rootp / d) for d in SUBDIRS])
    for d in SUBDIRS:
        (rootp / d).mkdir(parents=True, exist_ok=True)
    os.chmod(rootp / "xr", 0o700)
    for t in STUB_TOOLS:
        f = rootp / "stub" / t
        f.write_text("#!/bin/sh\nexit 1\n")
        os.chmod(f, 0o755)
    env = build_env(rootp)
    assert_inside(rootp, env)
    return env


def find_leftovers(root: Path | str, exes: Iterable[str], *, proc_root: str = "/proc",
                   self_pids: Iterable[int] = ()) -> list[int]:
    """找本次沙箱殘留的行程：以 /proc/<pid>/exe 與 cmdline 判斷，不使用 pgrep／pkill -f。

    命中條件：cmdline 含沙箱根目錄，或 exe 是受測執行檔且（cmdline 或 environ）含沙箱根目錄。
    """
    exe_set = {os.path.realpath(e) for e in exes}
    rootb = str(root).encode()
    skip = {os.getpid(), *self_pids}
    hits: list[int] = []
    try:
        names = os.listdir(proc_root)
    except OSError:
        return hits
    for n in names:
        if not n.isdigit() or int(n) in skip:
            continue
        base = f"{proc_root}/{n}"
        try:
            exe = os.path.realpath(os.readlink(f"{base}/exe"))
        except OSError:
            exe = ""
        try:
            cmd = Path(f"{base}/cmdline").read_bytes()
        except OSError:
            cmd = b""
        if rootb in cmd:
            hits.append(int(n))
            continue
        if exe in exe_set:
            try:
                env = Path(f"{base}/environ").read_bytes()
            except OSError:
                env = b""
            if rootb in env:
                hits.append(int(n))
    return hits
