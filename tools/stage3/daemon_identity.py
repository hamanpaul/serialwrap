"""Stage 3 daemon 行程身分的共用分類器（D-PR0；Stage 3 機制設計 r5 §2.③ ID-2、ID-2a）。

A、B 兩包的 runtime 與 launcher 位元組相同，SHA 也相同（設計發現 5），只比 SHA 分不出行程是哪一包的哪個元件，
所以分類一定要比 realpath 與 argv。本模組是唯一一份「行程實測分類」規則；之後 bridge（D-PR2b）、L2／L3（5B-3）、
blackbox 與 P-11（D-PR3）都只呼叫它，不得各自另寫一份。要改規則就另開 PR，並重跑 T-33、T-39a。

分類器只負責一類判定：「執行中的行程是哪一包的哪個元件」。輸入只有三樣：

- ``measurement``：一筆 live 量測（``realhw.deployed_content.live_daemon`` 的列）：``image_path``、``image_sha256``、
  ``argv``、``in_install``、``error``；
- ``manifest``：本側 release manifest，已解析成 dict；
- ``bundle_root``：本側 bundle 根目錄，必須是字串路徑（``str`` 或 ``__fspath__`` 回傳 ``str`` 的路徑物件）；bytes 或其他
  形狀一律 ``entry_unrecognized``。

它**不讀宣告的 implementation**（宣告守門屬 P-11 與 T3 的既有檢查），也**不知道啟動 prefix**（啟動入口守門只屬 P-11）。
這兩項守門的向量對分類器而言輸入完全相同，結果仍會是 python（T-39a 明確斷言這一點）。

規則（先看 manifest 的 daemon 有沒有 ``entry``；有則看 ``entry[0]`` 指向哪個元件，只套用該元件的分支）：

- 帶 ``entry``，``entry[0]`` 指向 runtime → python 分支：``image_path`` 等於 ``realpath(<bundle>/<runtime.path>)`` 且 SHA 等於
  ``runtime.sha256``；再比 ``argv[1:]`` 以 ``entry[1:]`` 開頭（結尾為 ``.py`` 的項目解析到 realpath 後比）；
- 帶 ``entry``，``entry[0]`` 指向 launcher → rust 分支（Stage 1／2 的 B）：``image_path`` 等於
  ``realpath(<bundle>/<launcher.path>)`` 且 SHA 等於 ``launcher.sha256``；不讀 argv，也不讀 runtime 欄位；
- 帶 ``entry``，兩者皆非或兩者同時指向 → ``entry_unrecognized``；
- **ID-2a 退役形狀**（Stage 3 的 B）：依契約 ``contracts/release_manifest.schema.json`` 的 stage ``"3"`` 分支，退役 manifest
  的 daemon **沒有** ``entry``、``runtime``、``package``，只有 launcher，所以不能靠 ``entry[0]`` 選分支。判別條件缺一不可：
  manifest 頂層 ``stage == "3"``（字串），``retirement`` 是物件且 ``python_daemon == "removed"``，且 daemon 沒有 ``entry`` 鍵、
  沒有 ``runtime`` 鍵（看鍵是否存在，不看值的真假）。符合時走 rust 分支，比對對象為 launcher（路徑與 SHA 同上），不讀 argv；
  launcher 欄位不合（缺漏、不是物件、``path`` 不是非空字串）→ ``entry_unrecognized``；``package`` 不在判別條件內；
- **其他缺 ``entry`` 的情況一律 ``entry_unrecognized``**：非退役 manifest 拿掉 entry、有退役標記卻帶 runtime、stage 為 ``"3"``
  但退役標記缺漏或值不對、帶標記但 stage 不是 ``"3"``。有退役標記（``stage`` 為 ``"3"`` 且 ``retirement.python_daemon`` 為
  ``"removed"``）卻帶 ``entry`` 也是 ``entry_unrecognized``：即使 ``entry[0]`` 指向 launcher 也不得判 rust。沒有退役標記的
  manifest 只能走 ID-2 原規則（帶 ``entry`` 且 ``entry[0]`` 指向 launcher）判 rust，缺 ``entry`` 到不了 rust；
- 四個較嚴邊界（fail-closed）：``entry[0]`` 同時指向 runtime 與 launcher → ``entry_unrecognized``；manifest 形狀不合 →
  ``entry_unrecognized``；宣告的 SHA 缺漏或不是字串 → ``sha_mismatch``（缺的是 SHA，不是 launcher 欄位不合）；python 分支
  argv 為空串列 → ``argv_missing``；
- 必要條件：``in_install is True`` 且 ``error is None``。
- **v053 E3 啟動檔分支**（rulings v053 P3／P8，唯一允許改的核對規則是「執行檔由複本改為啟動檔」）：python 分支中，
  manifest 宣告的 ``runtime.sha256`` 等於 ``python_launcher.LAUNCHER_SHA256`` 時，runtime 是內容固定的啟動檔，它以
  ``exec -a`` 執行主機的 ``/usr/bin/python3.12``。這類行程的 image 是主機直譯器，不在安裝目錄內，也不代表哪個安裝，
  所以改以 argv[0] 判定：

  - ``argv[0]`` 必須是絕對路徑，且 realpath 等於 ``realpath(<bundle>/<runtime.path>)``，取代 ``in_install``；不符、缺 argv、
    空 argv、相對路徑一律 ``not_in_install``（判不了即未知，不判成本安裝）；
  - ``image_path`` 必須等於 ``LAUNCHER_INTERPRETER`` 的 realpath，否則 ``image_not_entry``；
  - image 的 SHA 不比（主機直譯器不屬於 bundle，manifest 沒有它的 SHA）；argv 其餘比對規則不變（``argv_not_entry``）。

  ``runtime.sha256`` 不是啟動檔的 bundle（0.5.2 以前的直譯器複本）仍走原規則：image 必須是 bundle 內的複本，
  以主機直譯器執行的行程一律 ``not_in_install``。

已知差異（交 D-PR3）：argv 中相對路徑的 ``.py`` 項目，分類器不解析、判 ``argv_not_entry``（fail-closed）；現行 P-11 以檢查者的
cwd 做 realpath。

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

from tools.stage3 import python_launcher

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
    "launcher_in_install",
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


def _is_retired_marker(manifest: Mapping[str, Any]) -> bool:
    """ID-2a 的退役標記：``stage`` 是字串 ``"3"``，且 ``retirement`` 是物件、``python_daemon`` 為 ``"removed"``。"""
    retirement = manifest.get("retirement")
    return (
        manifest.get("stage") == "3"
        and isinstance(retirement, Mapping)
        and retirement.get("python_daemon") == "removed"
    )


def _declared(manifest: Any, bundle_root: Any) -> _Declared | None:
    """決定分支；無法判定（含 manifest 形狀不合）回 None，對應 ``entry_unrecognized``。

    退役形狀（ID-2a）沒有 ``entry``，直接走 rust 分支比對 launcher；其他一律依 ``entry[0]`` 選分支（ID-2）。
    """
    if not isinstance(manifest, Mapping):
        return None
    try:
        root = os.fspath(bundle_root)
        if not isinstance(root, str):
            return None  # bytes 路徑會與 manifest 的字串 path 混用而拋例外：只接受字串路徑
        bundle = os.path.realpath(root)
        daemon = manifest["components"]["daemon"]
    except (KeyError, TypeError, ValueError, OSError):
        return None
    if not isinstance(daemon, Mapping):
        return None
    if _is_retired_marker(manifest):
        # 有退役標記：不得帶 entry、runtime（鍵存在即算）；只看 launcher
        if "entry" in daemon or "runtime" in daemon:
            return None
        found = _component_path(daemon, "launcher", bundle)
        if found is None:
            return None
        return _Declared(RUST, found[0], found[1], [], bundle)
    if "entry" not in daemon:
        return None  # 非退役 manifest 缺 entry：到不了 rust
    entry = daemon["entry"]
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


def _argv0_path(measurement: Mapping[str, Any]) -> str | None:
    """量測列 argv[0] 的 realpath；argv 缺漏、為空、不是字串或不是絕對路徑時回 None。"""
    argv = measurement.get("argv")
    if not isinstance(argv, (list, tuple)) or not argv or not all(isinstance(item, str) for item in argv):
        return None
    head = argv[0]
    if not head or "\0" in head or not os.path.isabs(head):
        return None
    return _real(head)


def _image_is_launcher_interpreter(measurement: Mapping[str, Any]) -> bool:
    image = measurement.get("image_path")
    return isinstance(image, str) and os.path.normcase(image) == python_launcher.interpreter_realpath()


def _classify_launcher(measurement: Mapping[str, Any], declared: _Declared) -> tuple[str | None, str | None]:
    """v053 E3 啟動檔分支（見模組說明）；呼叫前已確認量測沒有錯誤。"""
    if _argv0_path(measurement) != declared.path:
        return None, NOT_IN_INSTALL
    if not _image_is_launcher_interpreter(measurement):
        return None, IMAGE_NOT_ENTRY
    if not _argv_matches(list(measurement["argv"]), declared):
        return None, ARGV_NOT_ENTRY
    return PYTHON, None


def launcher_in_install(measurement: Any, bundle_root: Any) -> bool:
    """以啟動檔啟動的行程是否屬於 ``bundle_root`` 這個安裝（供只看 ``in_install`` 的檢查使用）。

    成立條件缺一不可：量測沒有錯誤、image 是啟動檔執行的主機直譯器、argv[0] 是絕對路徑且 realpath 位於
    ``bundle_root`` 之內（依路徑階層比較）。判不了一律 False。純函式，不讀檔案內容。
    """
    if not isinstance(measurement, Mapping) or measurement.get("error") is not None:
        return False
    if not _image_is_launcher_interpreter(measurement):
        return False
    head = _argv0_path(measurement)
    try:
        root = os.fspath(bundle_root)
    except TypeError:
        return False
    if head is None or not isinstance(root, str) or not root or not os.path.isabs(root):
        return False
    base = _real(root)
    try:
        return head != base and os.path.commonpath([head, base]) == base
    except ValueError:
        return False


def classify(measurement: Any, manifest: Any, bundle_root: Any) -> tuple[str | None, str | None]:
    """把一筆 live 量測分類為 ``("python"|"rust", None)`` 或 ``(None, reason)``；規則見模組說明。"""
    declared = _declared(manifest, bundle_root)
    if declared is None:
        return None, ENTRY_UNRECOGNIZED
    if not isinstance(measurement, Mapping) or measurement.get("error") is not None:
        return None, MEASURE_ERROR
    if declared.branch == PYTHON and declared.sha256 == python_launcher.LAUNCHER_SHA256:
        return _classify_launcher(measurement, declared)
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
