"""`size` 子命令的量測：執行檔、剝符號後、安裝包解開後、壓縮包（同格式重壓）。

體積是決定性量測（檔案位元組數），不套用 load、行程數與差距規則；只要求雜湊相符、各輪數值相同。
"""
from __future__ import annotations

import gzip
import io
import lzma
import os
import subprocess
import tarfile
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

Stripper = Callable[[Path], int]


@dataclass
class SideSizeArgs:
    role: str  # base｜cand
    bin_dir: Path | None = None
    bundle_dir: Path | None = None
    archive: Path | None = None       # 已發布的壓縮包（基準的 gzip 原包）
    win_bin_dir: Path | None = None
    win_bundle_dir: Path | None = None
    win_zip: Path | None = None
    compress: str = "none"            # none｜gzip｜xz｜both


def tree_bytes(root: Path) -> int:
    """目錄內一般檔案的位元組總和（不跟隨符號連結，連結本身不計）。"""
    total = 0
    for dirpath, _dirs, files in os.walk(root, followlinks=False):
        for f in files:
            p = os.path.join(dirpath, f)
            if os.path.islink(p):
                continue
            total += os.lstat(p).st_size
    return total


class _Counter(io.RawIOBase):
    def __init__(self) -> None:
        self.n = 0

    def writable(self) -> bool:
        return True

    def write(self, b) -> int:  # type: ignore[override]
        self.n += len(b)
        return len(b)


def _tar_into(root: Path, tf: tarfile.TarFile) -> None:
    for dirpath, dirs, files in os.walk(root, followlinks=False):
        dirs.sort()
        for name in sorted(files) + [d for d in dirs if os.path.islink(os.path.join(dirpath, d))]:
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root)
            info = tf.gettarinfo(full, arcname=rel)
            info.mtime, info.uid, info.gid, info.uname, info.gname = 0, 0, 0, "", ""
            if info.isreg():
                with open(full, "rb") as fh:
                    tf.addfile(info, fh)
            else:
                tf.addfile(info)


def pack_size(root: Path, fmt: str) -> int:
    """決定性 tar（mtime／uid 歸零、檔名排序）後以 gzip（level 6）或 xz（preset 6）壓縮的位元組數。"""
    sink = _Counter()
    if fmt == "gzip":
        with gzip.GzipFile(fileobj=sink, mode="wb", compresslevel=6, mtime=0) as gz:
            with tarfile.open(fileobj=gz, mode="w|") as tf:
                _tar_into(root, tf)
    elif fmt == "xz":
        with lzma.LZMAFile(sink, mode="wb", preset=6) as xz:
            with tarfile.open(fileobj=xz, mode="w|") as tf:
                _tar_into(root, tf)
    else:
        raise ValueError(f"未知壓縮格式 {fmt}")
    return sink.n


def zip_size(root: Path) -> int:
    sink = _Counter()
    with zipfile.ZipFile(sink, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as zf:  # type: ignore[arg-type]
        for dirpath, dirs, files in os.walk(root, followlinks=False):
            dirs.sort()
            for name in sorted(files):
                full = os.path.join(dirpath, name)
                zi = zipfile.ZipInfo(os.path.relpath(full, root).replace(os.sep, "/"), date_time=(1980, 1, 1, 0, 0, 0))
                zi.compress_type = zipfile.ZIP_DEFLATED
                with open(full, "rb") as fh:
                    zf.writestr(zi, fh.read())
    return sink.n


def _opt_size(path: Path | None) -> float | None:
    return float(path.stat().st_size) if path is not None and path.is_file() else None


def measure_side(a: SideSizeArgs, stripper: Stripper | None) -> dict[str, float | None]:
    """回傳 {指標 id: 位元組數或 None}；None 代表本次沒提供該產物（判證據不足）。"""
    out: dict[str, float | None] = {}
    if a.bin_dir is not None:
        out["size.linux_daemon_bytes"] = _opt_size(a.bin_dir / "serialwrapd")
        out["size.linux_cli_bytes"] = _opt_size(a.bin_dir / "serialwrap")
        if stripper is not None:
            for key, name in (("size.linux_daemon_stripped_bytes", "serialwrapd"), ("size.linux_cli_stripped_bytes", "serialwrap")):
                p = a.bin_dir / name
                try:
                    out[key] = float(stripper(p)) if p.is_file() else None
                except (OSError, subprocess.SubprocessError):
                    out[key] = None  # strip 失敗：該列判證據不足，不拋例外
    if a.bundle_dir is not None:
        out["size.linux_unpacked_bytes"] = float(tree_bytes(a.bundle_dir))
        if a.compress in ("gzip", "both"):
            out["size.linux_archive_gzip_same_bytes"] = float(pack_size(a.bundle_dir, "gzip"))
        if a.compress in ("xz", "both"):
            out["size.linux_archive_xz_same_bytes"] = float(pack_size(a.bundle_dir, "xz"))
    # 跨格式列：基準是已發布的 gzip 原包，候選是 xz 重壓
    if a.role == "base":
        shipped = _opt_size(a.archive)
        if shipped is None and a.bundle_dir is not None and a.compress in ("gzip", "both"):
            shipped = out.get("size.linux_archive_gzip_same_bytes")
        out["size.linux_archive_xz_bytes"] = shipped
    else:
        out["size.linux_archive_xz_bytes"] = out.get("size.linux_archive_xz_same_bytes")
    if a.win_bin_dir is not None:
        out["size.win_daemon_bytes"] = _opt_size(a.win_bin_dir / "serialwrapd.exe")
        out["size.win_cli_bytes"] = _opt_size(a.win_bin_dir / "serialwrap.exe")
    if a.win_bundle_dir is not None:
        out["size.win_unpacked_bytes"] = float(tree_bytes(a.win_bundle_dir))
    zsize = _opt_size(a.win_zip)
    if zsize is None and a.win_bundle_dir is not None and a.compress != "none":
        zsize = float(zip_size(a.win_bundle_dir))
    out["size.win_zip_bytes"] = zsize
    return out
