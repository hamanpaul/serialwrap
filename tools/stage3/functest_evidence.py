"""func-test 逐案報告的共用讀法：「這筆 PASS／FAIL 能不能核對」只有本檔一份規則（Stage 3 機制設計 r5 BR-A1、DP-9）。

使用者有兩個：L1.5 adapter（``tools.stage3.suites.l15_functest``）與比較器（``tools.stage3.ab_diff``）。要改規則只改這裡。

- ``result_run_is_verifiable``：``func-test-report.json`` 的一筆 result 與它宣稱的 run 目錄是否相符（``case_id``、
  ``mode``、``run_index``、``evidence_dir``、run 的 ``manifest.json``）。PASS 與 FAIL 用同一套條件；
- ``result_for_run``：由報告取出某個 run 唯一的那筆 result；缺少或重複都不猜。

本檔只依賴標準函式庫，不載入 adapter 或比較器；回傳的原因是固定文字，不含報告內容或本機路徑。
"""

from __future__ import annotations

import json
from collections.abc import Mapping
from pathlib import Path
from typing import Any


REPORT_NAME = "func-test-report.json"
RUNNER = "bridge"


def json_object(path: Path) -> dict[str, Any] | None:
    """讀取 JSON 物件；讀不到、不是 UTF-8 JSON 或不是物件時回傳 ``None``。"""
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def result_run_is_verifiable(
    report_dir: Path,
    case_id: str,
    result: Mapping[str, Any],
    *,
    run_directories: Mapping[str, Path],
) -> bool:
    """以單一規則核對 PASS／FAIL result、其 run 路徑與 run manifest。

    ``report_dir`` 必須是已解析的絕對路徑；``run_directories`` 是呼叫端實際列舉到的 ``{run 名稱: 目錄}``。
    """
    run_index = result.get("run_index")
    if (result.get("case_id") != case_id or result.get("mode") != RUNNER
            or isinstance(run_index, bool) or not isinstance(run_index, int) or run_index < 0):
        return False
    run_name = str(run_index)
    evidence_dir = result.get("evidence_dir")
    if not isinstance(evidence_dir, str) or not evidence_dir:
        return False
    try:
        evidence_path = Path(evidence_dir)
        case_path = report_dir / case_id
        bridge_path = case_path / RUNNER
        run_path = bridge_path / run_name
        manifest_path = run_path / "manifest.json"
        if evidence_path.name != run_name:
            return False
        if case_path.is_symlink() or bridge_path.is_symlink() or run_path.is_symlink() or manifest_path.is_symlink():
            return False
        if evidence_path.resolve() != run_path.resolve():
            return False
    except (OSError, RuntimeError, ValueError):
        return False
    if run_directories.get(run_name) != run_path or not run_path.is_dir() or not manifest_path.is_file():
        return False
    manifest = json_object(manifest_path)
    return manifest is not None and manifest.get("case_id") == case_id and manifest.get("mode") == RUNNER


def result_for_run(report: Any, run_name: str) -> tuple[int | None, Mapping[str, Any] | None, str | None]:
    """逐案報告中 ``run_index`` 等於 ``run_name`` 的唯一一筆：``(索引, result, None)``；否則 ``(None, None, 原因)``。

    只挑出該列，不代表它可核對；``case_id``、``evidence_dir`` 等由 ``result_run_is_verifiable`` 判定。
    """
    if not isinstance(report, Mapping):
        return None, None, "report missing or invalid"
    results = report.get("results")
    if not isinstance(results, list):
        return None, None, "report has no results"
    found = [
        (index, item) for index, item in enumerate(results)
        if isinstance(item, Mapping) and type(item.get("run_index")) is int and str(item["run_index"]) == run_name
    ]
    if not found:
        return None, None, "no result for this run"
    if len(found) > 1:
        return None, None, "more than one result for this run"
    return found[0][0], found[0][1], None


__all__ = ["REPORT_NAME", "RUNNER", "json_object", "result_for_run", "result_run_is_verifiable"]
