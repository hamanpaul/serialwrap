"""Stage 3 daemon 行程身分的共用分類器（D-PR0；Stage 3 機制設計 r4 §2.③ ID-2）。

A、B 兩包的 runtime 與 launcher 位元組相同，SHA 也相同（設計發現 5），只比 SHA 分不出行程是哪一包的哪個元件，
所以分類一定要比 realpath 與 argv。本模組是唯一一份「行程實測分類」規則；之後 bridge（D-PR2b）、L2／L3（5B-3）、
blackbox 與 P-11（D-PR3）都只呼叫它，不得各自另寫一份。要改規則就另開 PR，並重跑 T-33、T-39a。

分類器只負責一類判定：「執行中的行程是哪一包的哪個元件」。輸入只有三樣：

- ``measurement``：一筆 live 量測（``realhw.deployed_content.live_daemon`` 的列）：``image_path``、``image_sha256``、
  ``argv``、``in_install``、``error``；
- ``manifest``：本側 release manifest，已解析成 dict；
- ``bundle_root``：本側 bundle 根目錄。

它**不讀宣告的 implementation**（宣告守門屬 P-11 與 T3 的既有檢查），也**不知道啟動 prefix**（啟動入口守門只屬 P-11）。
這兩項守門的向量對分類器而言輸入完全相同，結果仍會是 python（T-39a 明確斷言這一點）。

規則（先看 ``entry[0]`` 指向哪個元件，只套用該元件的分支）：

- ``entry[0]`` 指向 runtime → python 分支：``image_path`` 等於 ``realpath(<bundle>/<runtime.path>)`` 且 SHA 等於
  ``runtime.sha256``；再比 ``argv[1:]`` 以 ``entry[1:]`` 開頭（結尾為 ``.py`` 的項目解析到 realpath 後比）；
- ``entry[0]`` 指向 launcher → rust 分支：``image_path`` 等於 ``realpath(<bundle>/<launcher.path>)`` 且 SHA 等於
  ``launcher.sha256``；不讀 argv，也不讀 runtime 欄位（Stage 3 退役形狀的 manifest 沒有 runtime，不算錯誤）；
- 兩者皆非（或兩者同時指向）→ ``entry_unrecognized``；
- 必要條件：``in_install is True`` 且 ``error is None``。

輸出 ``(implementation, reason)``：成功為 ``("python" | "rust", None)``；失敗為 ``(None, reason)``，``reason`` 是依
``REASON_ORDER`` 固定順序第一個不成立的檢查。缺 argv 或為 null 時 python 分支一定不成立（``argv_missing``，fail-closed），
所以 argv 在量測列中是選填，不會放鬆核對。

本函式是純函式：不讀檔案內容、不啟動行程、不拋例外；輸入形狀不合一律以 fail-closed 的 reason 回報，且回傳值
只含受控的代碼，不帶路徑、SHA 或 argv 內容。
"""

from __future__ import annotations

import os
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

PYTHON = "python"
RUST = "rust"

ENTRY_UNRECOGNIZED = "entry_unrecognized"
MEASURE_ERROR = "measure_error"
NOT_IN_INSTALL = "not_in_install"
IMAGE_NOT_ENTRY = "image_not_entry"
SHA_MISMATCH = "sha_mismatch"
ARGV_MISSING = "argv_missing"
ARGV_NOT_ENTRY = "argv_not_entry"

# None 時 reason 取這個固定順序中第一個不成立的檢查（ID-2）。
REASON_ORDER: tuple[str, ...] = (
    ENTRY_UNRECOGNIZED,
    MEASURE_ERROR,
    NOT_IN_INSTALL,
    IMAGE_NOT_ENTRY,
    SHA_MISMATCH,
    ARGV_MISSING,
    ARGV_NOT_ENTRY,
)

__all__ = [
    "ARGV_MISSING",
    "ARGV_NOT_ENTRY",
    "ENTRY_UNRECOGNIZED",
    "IMAGE_NOT_ENTRY",
    "MEASURE_ERROR",
    "NOT_IN_INSTALL",
    "PYTHON",
    "REASON_ORDER",
    "RUST",
    "SHA_MISMATCH",
    "classify",
]


def _real(path: str) -> str:
    """realpath 後再做大小寫正規化（POSIX 為恆等，Windows 路徑不分大小寫）；不拋例外（含 NUL 的路徑原樣比對）。"""
    try:
        return os.path.normcase(os.path.realpath(path))
    except (ValueError, OSError):
        return os.path.normcase(path)


@dataclass(frozen=True)
class _Declared:
    """manifest 宣告的入口：分支、入口元件的 realpath 與 SHA、入口 argv、已解析的 bundle 根目錄。"""

    branch: str
    path: str
    sha256: str | None
    entry: list[str]
    bundle: str


def _component_path(daemon: Mapping[str, Any], key: str, bundle: str) -> tuple[str, str | None] | None:
    """元件的（realpath, 宣告 SHA）；沒有該元件或路徑欄位不合時回 None。SHA 缺漏時為 None（之後必然不符）。"""
    component = daemon.get(key)
    if not isinstance(component, Mapping):
        return None
    rel = component.get("path")
    if not isinstance(rel, str) or not rel:
        return None
    sha = component.get("sha256")
    return _real(os.path.join(bundle, rel)), sha if isinstance(sha, str) else None


def _declared(manifest: Any, bundle_root: Any) -> _Declared | None:
    """依 ``entry[0]`` 決定分支；無法判定（含 manifest 形狀不合）回 None，對應 ``entry_unrecognized``。"""
    try:
        bundle = os.path.realpath(os.fspath(bundle_root))
        daemon = manifest["components"]["daemon"]
        entry = daemon["entry"]
    except (KeyError, TypeError, ValueError, OSError):
        return None
    if not isinstance(daemon, Mapping):
        return None
    if not isinstance(entry, (list, tuple)) or not entry or not all(isinstance(item, str) for item in entry):
        return None
    head = _real(os.path.join(bundle, entry[0]))
    hits = [
        (branch, found)
        for branch, found in (
            (PYTHON, _component_path(daemon, "runtime", bundle)),
            (RUST, _component_path(daemon, "launcher", bundle)),
        )
        if found is not None and found[0] == head
    ]
    if len(hits) != 1:
        return None
    branch, (path, sha) = hits[0]
    return _Declared(branch, path, sha, list(entry), bundle)


def _argv_matches(argv: list[str], declared: _Declared) -> bool:
    """``argv[1:]`` 以 ``entry[1:]`` 開頭；結尾為 ``.py`` 的項目解析到 realpath 後比較。

    entry 的 ``.py`` 項目相對於 bundle 根目錄解析；argv 的 ``.py`` 項目只解析絕對路徑。相對路徑無法在不知道
    daemon 工作目錄時解析，保持原樣（不會等於已解析的絕對路徑，因此不符，fail-closed）。
    """
    wanted = [
        _real(os.path.join(declared.bundle, item)) if item.endswith(".py") else item for item in declared.entry[1:]
    ]
    actual = [
        _real(item) if item.endswith(".py") and os.path.isabs(item) else item for item in argv[1 : 1 + len(wanted)]
    ]
    return actual == wanted


def classify(measurement: Any, manifest: Any, bundle_root: Any) -> tuple[str | None, str | None]:
    """把一筆 live 量測分類為 ``("python"|"rust", None)`` 或 ``(None, reason)``；規則見模組說明。"""
    declared = _declared(manifest, bundle_root)
    if declared is None:
        return None, ENTRY_UNRECOGNIZED
    if not isinstance(measurement, Mapping) or measurement.get("error") is not None:
        return None, MEASURE_ERROR
    if measurement.get("in_install") is not True:
        return None, NOT_IN_INSTALL
    image = measurement.get("image_path")
    if not isinstance(image, str) or os.path.normcase(image) != declared.path:
        return None, IMAGE_NOT_ENTRY
    sha = measurement.get("image_sha256")
    if not isinstance(sha, str) or sha != declared.sha256:
        return None, SHA_MISMATCH
    if declared.branch == RUST:
        return RUST, None
    argv = measurement.get("argv")
    if not isinstance(argv, (list, tuple)) or not argv or not all(isinstance(item, str) for item in argv):
        return None, ARGV_MISSING
    if not _argv_matches(list(argv), declared):
        return None, ARGV_NOT_ENTRY
    return PYTHON, None
