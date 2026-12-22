"""證據檔的行程內互斥附加寫入。

`parallel` 步驟的子執行緒會同時寫同一個 NDJSON 檔。Windows 的附加寫入不是原子的：先移到檔尾、再寫，兩個執行緒
可能取到同一個檔尾位置，後寫的蓋掉先寫的，整列遺失。所有由多個執行緒共用、逐次開檔附加的證據檔一律經本模組寫入。
"""
from __future__ import annotations

import pathlib
import threading

# 可重入：呼叫端需要把「決定 seq」與「寫入」放在同一個臨界區時，可以先持有再呼叫 append_line。
LOCK = threading.RLock()


def append_line(path: pathlib.Path, line: str) -> None:
    """在互斥下附加一列（自動補換行），關檔後才釋放。"""
    with LOCK:
        with path.open("a", encoding="utf-8") as stream:
            stream.write(line + "\n")
            stream.flush()


__all__ = ["LOCK", "append_line"]
