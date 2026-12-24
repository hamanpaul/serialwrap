"""「CI 不執行的測試」清單：逐支列出並附理由，實際不執行的集合必須與清單完全相同。

用途：測試漏掛標記、被標成 `#[ignore]` 或改了選取條件時，不能悄悄從 CI 消失；一定要有人改清單並寫下理由。
格式：`{"schema": "ci-exclusions.v1", "tests": {"<nodeid>": "<理由>"}}`。
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

SCHEMA = "ci-exclusions.v1"


class ExclusionError(ValueError):
    """清單格式不合。"""


def _unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        seen: set[str] = set()
        repeated = [key for key, _value in pairs if key in seen or seen.add(key)]
        raise ExclusionError(f"清單有重複的項目：{repeated[:10]}")
    return result


def load(path: Path) -> dict[str, str]:
    """回傳 `{nodeid: 理由}`；重複、空理由、未排序或格式不合都報錯。"""
    try:
        payload = json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=_unique)
    except ExclusionError as exc:
        raise ExclusionError(f"{path}：{exc}") from exc
    except (OSError, ValueError) as exc:
        raise ExclusionError(f"無法讀取 {path}：{exc}") from exc
    tests = payload.get("tests") if isinstance(payload, dict) else None
    if not isinstance(payload, dict) or payload.get("schema") != SCHEMA or not isinstance(tests, dict):
        raise ExclusionError(f"{path} 不是 {SCHEMA}")
    without_reason = [name for name, reason in tests.items() if not isinstance(reason, str) or not reason.strip()]
    if without_reason:
        raise ExclusionError(f"{path} 有項目沒有理由：{without_reason[:10]}")
    if list(tests) != sorted(tests):
        raise ExclusionError(f"{path} 的項目必須依 nodeid 排序")
    return tests
