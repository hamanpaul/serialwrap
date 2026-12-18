"""Stage 3 N1a 的實例根登記表（design-newwork §2.2 N1a-10，``stage3-instance-roots.v1``）。

黑箱測試的 harness 會自建暫存目錄（``isolated_env`` 的隔離根、``bb_p7``／``p8_fixtures``／``slice21`` 的短路徑 socket 根），
這些目錄在 A、B 兩側 run 各不相同。設了 ``SW_STAGE3_INSTANCE_ROOTS=<run>/source/instance-roots.json`` 時，建根處經
``bb_harness.register_instance_root(path, kind)`` 登記到本模組；pytest session 結束時由
``tests/resource_report_plugin.py`` 讀取登記表並與 ``--basetemp`` 一起寫成 roots 檔，供比較端（``tools/stage3/ab_diff.py``）
把各側的暫存根替換成 ``<ROOT:label>`` 占位符。

登記規則：

- label 為 ``<種類>-<登記序號>``（``iso-0``、``p7-0``、``p8-0``、``s21-0``…）；序號依種類各自從 0 起算，
  由測試碼的執行順序決定，所以 A、B 兩側執行同一份測試碼時 label 集合相同。
- 同一路徑只登記一次（``prepare_root`` 與 ``start_daemon(reuse_dirs=True)`` 會對同一個根呼叫兩次 ``isolated_env``）；
  重複登記回傳原 label，不消耗序號。
- **未設環境變數時完全不動作**：不登記、不計數、不驗證參數。

本模組以固定名稱 ``sw_stage3_instance_roots`` 登記在 ``sys.modules``（見 ``bb_harness``），使同一行程內所有 helper
與 plugin 共用同一份登記表；stdlib-only，不得 import sw_core／serialwrap／serialwrapd。
"""
from __future__ import annotations

import os
import re
import threading

ROOTS_ENV = "SW_STAGE3_INSTANCE_ROOTS"
MODULE_NAME = "sw_stage3_instance_roots"
SCHEMA_VERSION = "stage3-instance-roots.v1"
# label 為 ``<kind>-<n>``，須符合比較端的 ``^[a-z][a-z0-9_-]{0,31}$``；kind 本身不含 ``-``，且預留序號的位數。
_KIND_RE = re.compile(r"[a-z][a-z0-9_]{0,24}")

_LOCK = threading.Lock()
_ROOTS: list[tuple[str, str]] = []          # (label, path)，依登記順序
_COUNTERS: dict[str, int] = {}
_BY_PATH: dict[str, str] = {}               # 正規化路徑 → label


def _normalize(path: str | os.PathLike[str]) -> str:
    return os.path.abspath(os.fspath(path))


def register_instance_root(path: str | os.PathLike[str], kind: str) -> str | None:
    """登記一個 harness 自建的暫存根；回傳 label。未設 ``SW_STAGE3_INSTANCE_ROOTS`` 時什麼都不做並回傳 ``None``。"""
    if not os.environ.get(ROOTS_ENV):
        return None
    if not isinstance(kind, str) or _KIND_RE.fullmatch(kind) is None:
        raise ValueError(f"instance root kind 不合法：{kind!r}")
    normalized = _normalize(path)
    key = os.path.normcase(normalized)
    with _LOCK:
        existing = _BY_PATH.get(key)
        if existing is not None:
            return existing
        index = _COUNTERS.get(kind, 0)
        _COUNTERS[kind] = index + 1
        label = f"{kind}-{index}"
        _ROOTS.append((label, normalized))
        _BY_PATH[key] = label
        return label


def registered() -> list[tuple[str, str]]:
    """目前已登記的 ``(label, path)``（依登記順序；回傳複本）。"""
    with _LOCK:
        return list(_ROOTS)


__all__ = ["MODULE_NAME", "ROOTS_ENV", "SCHEMA_VERSION", "register_instance_root", "registered"]
