"""測試加速：相同內容的 YAML 只解析一次（issue 516）。

需要的測試檔以一行匯入啟用，只影響該檔：

    from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用

只給「反覆讀同一份大 YAML」的檔案用；其他檔案套用沒有好處（實測過 Stage 3 以外最慢的幾個檔案，時間不變）。
"""
from __future__ import annotations

import contextlib
import copy
import hashlib
import pickle
from collections.abc import Iterator
from typing import Any
from unittest import mock

import pytest
import yaml

_YAML_PARSE_CACHE: dict[tuple[str, str, int], bytes] = {}
_YAML_PARSE_CACHE_LIMIT = 256


@contextlib.contextmanager
def yaml_parse_cache() -> Iterator[None]:
    """測試專用：在 context 內以輸入內容為鍵快取 ``yaml.safe_load`` 的結果。

    Stage 3 工具一次執行會在 required_cases、suites 與 ab_manifest 內反覆解析同一份 ``cases.yaml``
    （約數十次）。工具一次只跑一個 run，這個成本可以接受；但測試檔有數十到數百個 run，純 Python
    解析佔了大半執行時間，會拖長 CI（issue 516：套用後這些檔案快 2～13 倍）。
    - 只快取 ``str``／``bytes`` 輸入；串流輸入照原樣交給原函式。
    - ``safe_load`` 對這兩種輸入是純函式；每次回傳獨立的新物件，呼叫端改動結果不影響快取或其他呼叫端。
    - 解析失敗不快取，每次照原樣拋出。
    - 快取以「輸入型別＋內容 SHA-256」為鍵，跨測試共用（``safe_load`` 對同一內容恆回相同結構，
      共用不改變任何測試看到的值）；結果以 pickle 位元組保存，每次回傳都是新解出的獨立物件。
      快取有容量上限，超過時丟棄最舊的項目。
    - 離開 context 即還原 ``yaml.safe_load``；context 外的解析不經快取。
    - 產品碼一律以 ``yaml.safe_load(...)`` 呼叫，所以只 patch 這個模組屬性，不改產品碼。
    """
    original = yaml.safe_load

    def cached_safe_load(stream: Any) -> Any:
        if not isinstance(stream, (str, bytes)):
            return original(stream)
        data = stream.encode("utf-8", "surrogatepass") if isinstance(stream, str) else stream
        key = (type(stream).__name__, hashlib.sha256(data).hexdigest(), len(data))
        blob = _YAML_PARSE_CACHE.get(key)
        if blob is None:
            value = original(stream)
            try:
                blob = pickle.dumps(value, protocol=pickle.HIGHEST_PROTOCOL)
            except Exception:  # noqa: BLE001 - 無法序列化的結果不快取，照原樣回深複本
                return copy.deepcopy(value)
            _YAML_PARSE_CACHE[key] = blob
            while len(_YAML_PARSE_CACHE) > _YAML_PARSE_CACHE_LIMIT:
                _YAML_PARSE_CACHE.pop(next(iter(_YAML_PARSE_CACHE)))
        return pickle.loads(blob)

    with mock.patch.object(yaml, "safe_load", cached_safe_load):
        yield


@pytest.fixture(scope="module", autouse=True)
def cached_yaml() -> Iterator[None]:
    """匯入到測試檔即對整個檔案啟用快取（含該檔 module 範圍的 fixture）。"""
    with yaml_parse_cache():
        yield
