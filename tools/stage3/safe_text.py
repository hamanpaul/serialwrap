"""Stage 3 回傳文字（`SuiteRun.notes`、`verify_frozen` 違規字串）的受控值產生器。

2026-12-03 編排者裁決（T6-1 第 10 輪第 2 項、第 11 輪第 2 項）：報告與回傳文字的任何欄位都不得寫入完整的
例外字串，只記例外型別名稱與受控的原因碼。本模組是唯一允許把「例外、路徑、外部自由文字」轉成回傳文字的地方：

- ``exception_label``：型別名稱，``HarnessError`` 且 ``code`` 在原因碼登錄表內時加 ``(<code>)``；
- ``token_label``／``name_label``：識別字詞與行程名稱，不符規則一律 ``<withheld>``；
- ``option_label``：命令列參數只保留選項名稱（``=`` 之前），值一律不印；
- ``path_label``：可攜 repo 相對路徑才原樣保留，絕對路徑、含空白／控制字元／非 ASCII 者 ``<withheld>``；
- ``value_label``：int／None／bool 照印，其他物件只記型別名稱；
- ``hex_label``：40～64 位小寫十六進位才照印。

所有函式都在 ``except`` 區塊內使用，因此絕不拋例外、不呼叫物件的 ``__str__``／``__repr__``。
格式與 T6-1（``ab_runner._exception_label``）一致：``<TypeName>`` 或 ``<TypeName>(<CODE>)``。
"""

from __future__ import annotations

import re
from typing import Any

from tools.stage3 import reason_codes
from tools.stage3.reason_codes import HarnessError

WITHHELD = "<withheld>"

_TYPE_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,63}")
_TOKEN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:+@=-]{0,127}")
_OPTION = re.compile(r"-{1,2}[A-Za-z][A-Za-z0-9-]{0,63}")
_NAME = re.compile(r"[A-Za-z0-9_.:+@=() -]{1,32}")
_PATH_PART = re.compile(r"[A-Za-z0-9_.@+=-]+")
_HEX = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
_PATH_MAX = 256


def _type_name(value: Any, fallback: str = "Exception") -> str:
    """型別名稱；只讀類別屬性。名稱不是 Python 識別字或讀取失敗時退回 ``fallback``。"""
    try:
        name = type(value).__name__
        if type(name) is str and _TYPE_NAME.fullmatch(name):
            return name
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        pass
    return fallback


def exception_label(exc: BaseException) -> str:
    """例外的唯一允許表示：型別名稱，加上 ``HarnessError`` 的受控原因碼（不讀 ``detail``、``args``）。"""
    name = _type_name(exc)
    try:
        if isinstance(exc, HarnessError):
            code = exc.__dict__.get("code")
            if type(code) is str and code in reason_codes._load_registry():
                return f"{name}({code})"
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        pass
    return name


def token_label(value: Any) -> str:
    """識別字詞（case id、suite 名、component、board、目錄項目名）。"""
    if type(value) is str and _TOKEN.fullmatch(value):
        return value
    return WITHHELD


def option_label(value: Any) -> str:
    """命令列參數 token：選項只留名稱（``--repeat=5`` → ``--repeat``），值可能是路徑，不印；非選項走 ``token_label``。"""
    if type(value) is str:
        name, _sep, _rest = value.partition("=")
        if _OPTION.fullmatch(name):
            return name
    return token_label(value)


def name_label(value: Any) -> str:
    """行程名稱（``/proc`` 的 comm）：有界、可印 ASCII、不含路徑分隔字元。"""
    if type(value) is str and _NAME.fullmatch(value):
        return value
    return WITHHELD


def path_label(value: Any) -> str:
    """可攜 repo 相對路徑才原樣保留；絕對路徑、``..``、空片段、空白、控制字元、非 ASCII 一律 ``<withheld>``。"""
    if type(value) is not str or not value or len(value) > _PATH_MAX:
        return WITHHELD
    parts = value.split("/")
    for part in parts:
        if part in (".", "..") or not _PATH_PART.fullmatch(part):
            return WITHHELD
    return value


def value_label(value: Any) -> str:
    """數值類外部欄位（rc、timed_out）：int／None／bool 照印，其他物件只記型別名稱。"""
    if value is None or type(value) is bool:
        return repr(value)
    if type(value) is int:
        return int.__repr__(value)
    return _type_name(value, "object")


def hex_label(value: Any) -> str:
    """git 物件或 revision 的輸出：只有 40 或 64 位小寫十六進位才照印。"""
    if type(value) is str and _HEX.fullmatch(value):
        return value
    return WITHHELD


__all__ = [
    "WITHHELD",
    "exception_label",
    "hex_label",
    "name_label",
    "path_label",
    "token_label",
    "value_label",
]
