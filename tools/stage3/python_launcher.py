"""v053 E3 P1／P3：bundle ``py/bin/python3`` 啟動檔的固定常數（Stage 3 身分核對共用）。

自 0.5.3 起，Linux bundle 的 ``py/bin/python3`` 不再是直譯器複本，而是內容固定的啟動檔
（``scripts/rust/bundle-python3-launcher``），以 ``exec -a "$0"`` 執行主機的 ``/usr/bin/python3.12``。
因此以啟動檔啟動的行程：

- ``/proc/<pid>/exe`` 是主機直譯器（``LAUNCHER_INTERPRETER`` 的 realpath），不在安裝目錄內，也不能代表「哪個安裝」；
- ``/proc/<pid>/cmdline`` 的 argv[0] 是 bundle 內啟動檔的路徑，才是判定安裝的依據。

manifest 的 ``components.daemon.runtime.sha256`` 等於 ``LAUNCHER_SHA256`` 時，該 bundle 的 runtime 是啟動檔；
0.5.2 以前的 bundle（直譯器複本）SHA 不同，沿用原規則。``LAUNCHER_SHA256`` 與檔案位元組的綁定由
``tests/test_v053_slim_bundle.py`` 檢查；改動啟動檔必須同步更新本常數，並視為身分規則變更。
"""

from __future__ import annotations

import hashlib
import os

LAUNCHER_INTERPRETER = "/usr/bin/python3.12"
LAUNCHER_SHA256 = "09a9b4b1a3d63caafe4903c52cafed1182e7ff5f375ace5bee14757b50b12eba"

__all__ = ["LAUNCHER_INTERPRETER", "LAUNCHER_SHA256", "interpreter_realpath", "is_launcher_file"]


def interpreter_realpath() -> str:
    """啟動檔所執行的主機直譯器的 realpath（``/proc/<pid>/exe`` 會呈現的值）；大小寫依平台正規化。"""
    try:
        return os.path.normcase(os.path.realpath(LAUNCHER_INTERPRETER))
    except (OSError, ValueError):
        return os.path.normcase(LAUNCHER_INTERPRETER)


def is_launcher_file(path: str) -> bool:
    """``path`` 是一般檔且位元組等於啟動檔；讀不到或不是一般檔一律 False（判不了即不是）。"""
    try:
        if not os.path.isfile(path) or os.path.getsize(path) > 64 * 1024:
            return False
        with open(path, "rb") as handle:
            return hashlib.sha256(handle.read()).hexdigest() == LAUNCHER_SHA256
    except (OSError, ValueError):
        return False
