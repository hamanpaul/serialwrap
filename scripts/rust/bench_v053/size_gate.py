"""CI 體積上限檢查：剝符號後的執行檔大小對照設定檔門檻。

- 只 strip「複本」，不動 bundle 本身（後面還要給黑箱測試與雜湊核對使用）。
- mode=warn：超限輸出 `::warning::`，結束碼 0；mode=fail：超限結束碼 1。
- 缺檔、strip 失敗屬基礎設施錯誤，不論 mode 一律結束碼 2（不得靜默略過）。
- E4 定案後只需把 size_limits.json 的 mode 改成 fail。
- `listed` 的執行檔只列出體積，不判定；目錄裡沒有也只說明（基準版本還沒有這些檔案）。
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path
from typing import Callable

HERE = Path(__file__).resolve().parent
CONFIG_PATH = HERE / "size_limits.json"

EXIT_OK = 0
EXIT_OVER_LIMIT = 1
EXIT_ERROR = 2


def load_config(path: Path | str | None = None) -> dict:
    cfg = json.loads(Path(path or CONFIG_PATH).read_text(encoding="utf-8"))
    if cfg.get("mode") not in ("warn", "fail"):
        raise ValueError(f"size_limits.json 的 mode 必須是 warn 或 fail，目前為 {cfg.get('mode')!r}")
    return cfg


Stripper = Callable[[Path, list[str]], int]


def strip_copy(src: Path, strip_cmd: list[str]) -> int:
    """把 src 複製到暫存目錄、剝符號後回傳大小；原檔不動。"""
    with tempfile.TemporaryDirectory(prefix="sw.sizegate.") as d:
        dst = Path(d) / src.name
        shutil.copyfile(src, dst)
        os.chmod(dst, 0o755)
        subprocess.run([*strip_cmd, str(dst)], check=True, capture_output=True, timeout=300)
        return dst.stat().st_size


def run(bin_dir: Path | str, *, config_path: Path | str | None = None, platform: str = "linux",
        sizer: Callable[[Path, list[str]], int] = strip_copy, out: Callable[[str], None] = print) -> int:
    cfg = load_config(config_path)
    limits: dict[str, int] = cfg["limits"][platform]
    over: list[str] = []

    def measure(name: str) -> int | None:
        try:
            return sizer(Path(os.path.realpath(Path(bin_dir) / name)), list(cfg["strip_cmd"]))
        except (OSError, subprocess.SubprocessError) as e:
            out(f"::error title=體積上限::{name} 剝符號失敗：{e}")
            return None

    for name in cfg.get("listed", {}).get(platform, []):
        if not (Path(bin_dir) / name).is_file():
            out(f"{name}：目錄裡沒有這支執行檔，未列出體積")
            continue
        size = measure(name)
        if size is None:
            return EXIT_ERROR
        out(f"{name}：剝符號後 {size:,} B，沒有上限，不計入主執行檔")
    for name, limit in limits.items():
        exe = Path(bin_dir) / name
        if not exe.is_file():
            out(f"::error title=體積上限::找不到 {exe}")
            return EXIT_ERROR
        size = measure(name)
        if size is None:
            return EXIT_ERROR
        ratio = size / limit
        line = f"{name}：剝符號後 {size:,} B，上限 {limit:,} B（{ratio:.2f} 倍上限）"
        if size > limit:
            over.append(name)
            level = "warning" if cfg["mode"] == "warn" else "error"
            tail = "（E4 定案前只警告）" if cfg["mode"] == "warn" else ""
            out(f"::{level} title=體積上限::{line} 超限{tail}")
        else:
            out(f"{line}，未超限")
    if over and cfg["mode"] == "fail":
        return EXIT_OVER_LIMIT
    return EXIT_OK
