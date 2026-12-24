"""受測執行檔的身分核對（SHA-256）、主機與 commit 資訊。"""
from __future__ import annotations

import hashlib
import json
import os
import platform
import socket
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
BASELINES_PATH = HERE / "baselines.json"
EXE_NAMES = ("serialwrapd", "serialwrap")


class HashMismatch(Exception):
    """雜湊與期望值不符、檔案缺失或不可執行：拒絕量測。"""


def sha256_file(path: Path | str, chunk: int = 1 << 20) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            b = f.read(chunk)
            if not b:
                break
            h.update(b)
    return h.hexdigest()


def pinned(label: str, path: Path | str | None = None) -> dict[str, str]:
    data = json.loads(Path(path or BASELINES_PATH).read_text(encoding="utf-8"))
    try:
        return dict(data["baselines"][label]["sha256"])
    except KeyError as e:
        raise HashMismatch(f"沒有名為 {label!r} 的內建基準雜湊；請以 --base-sha256 明確指定") from e


def parse_expect(items: list[str] | None) -> dict[str, str]:
    """`NAME=HEX`（可重複）→ dict；NAME 只接受 serialwrapd／serialwrap。"""
    out: dict[str, str] = {}
    for it in items or ():
        name, sep, hexd = it.partition("=")
        if not sep or name not in EXE_NAMES or len(hexd) != 64 or any(c not in "0123456789abcdef" for c in hexd.lower()):
            raise HashMismatch(f"--*-sha256 需要 NAME=64 位十六進位（NAME 為 {'／'.join(EXE_NAMES)}）：{it!r}")
        out[name] = hexd.lower()
    return out


def verify_dir(label: str, bin_dir: Path | str, expected: dict[str, str] | None) -> dict[str, dict[str, Any]]:
    """核對 bin_dir 內兩個執行檔。expected 缺的名稱只記錄不核對（verified=False）。

    任何不符、缺檔、不可執行都丟 HashMismatch；呼叫端必須拒跑且不得產生任何判定列。
    """
    out: dict[str, dict[str, Any]] = {}
    for name in EXE_NAMES:
        p = Path(bin_dir) / name
        if not p.is_file():
            raise HashMismatch(f"{label}：找不到 {p}")
        if not os.access(p, os.X_OK):
            raise HashMismatch(f"{label}：{p} 不可執行")
        real = Path(os.path.realpath(p))
        digest = sha256_file(real)
        want = (expected or {}).get(name)
        if want is not None and digest != want.lower():
            raise HashMismatch(f"{label}：{name} 雜湊不符（實際 {digest}，期望 {want}），拒絕量測")
        out[name] = {"path": str(real), "size": real.stat().st_size, "sha256": digest, "verified": want is not None}
    return out


def recheck(info: dict[str, dict[str, Any]]) -> list[str]:
    """量測結束後再算一次雜湊；回傳被改動的檔名（非空代表整次結果必須作廢）。"""
    changed = []
    for name, rec in info.items():
        try:
            if sha256_file(rec["path"]) != rec["sha256"]:
                changed.append(name)
        except OSError:
            changed.append(name)
    return changed


def same_binaries(base: dict[str, dict[str, Any]], cand: dict[str, dict[str, Any]]) -> bool:
    """基準與候選是否為完全相同的兩個檔案內容（校準模式的唯一判斷依據）。"""
    return all(base[n]["sha256"] == cand[n]["sha256"] for n in EXE_NAMES)


def host_info() -> dict[str, Any]:
    info: dict[str, Any] = {
        "hostname": socket.gethostname(), "system": platform.system(), "release": platform.release(),
        "machine": platform.machine(), "python": platform.python_version(), "cpu_count": os.cpu_count(),
    }
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                info["mem_total_kb"] = int(line.split()[1])
                break
        info["loadavg"] = Path("/proc/loadavg").read_text().split()[:3]
    except OSError:
        pass
    return info


def commit_info(repo: Path | str) -> dict[str, Any]:
    import subprocess

    def git(*args: str) -> str:
        return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, timeout=30).stdout.strip()

    try:
        return {"commit": git("rev-parse", "HEAD"), "dirty": bool(git("status", "--porcelain", "--untracked-files=no"))}
    except (OSError, subprocess.SubprocessError):
        return {"commit": None, "dirty": None}
