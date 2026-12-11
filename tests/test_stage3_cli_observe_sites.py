# tests/test_stage3_cli_observe_sites.py
"""P9-T5B 子 PR 5B-2：CLI 觀測的「迴圈內呼叫位置」靜態清單（design-newwork §7.2(1)、§7.4）。

測試本體自寫的輪詢迴圈不會被自動排除：輪詢 helper 內部一律傳 ``observe=False``，但測試在 ``while``／``for``
迴圈內直接呼叫 4 個 helper 時，是否要記錄只能由呼叫處的**明確參數**決定（不得依呼叫內容猜測）。本檔是強制
「明確參數」的 lint，不是依內容推斷：

- 範圍：T1 鎖的 Linux L1.5 出口中 ``suite == contract-blackbox`` 的 57 案所屬的測試模組（取自 ``cases.yaml`` 的 ``source_ref``）；
- 位置：``while``／``for``／推導式的**迴圈範圍**內（``for`` 的 iter、``while`` 的 else、推導式的第一個 iter 只求值一次，
  不算；巢狀函式／類別定義另起範圍）呼叫 ``run_cli``（``bb_harness`` 與 ``bb_l15``）、``sw``（``Slice21Daemon``）、
  ``cli_json``（``bb_p7``）；
- 每個位置都必須帶 ``observe=<True|False>`` 關鍵字；
- 掃描結果必須與 PR 附的清單全等：``tests/fixtures/cli_observe_loop_sites.json``
  （``{"schema_version": 1, "sites": {"<模組>::<函式限定名>::<helper>#<序號>": "True"|"False"}}``，
  序號為該函式內同一 helper 的迴圈內呼叫依原始碼順序自 0 起算）。清單由非實作者審閱。

本檔為 core_portable、memory_only：只讀原始碼的 AST，不啟動任何行程。
"""
from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

import pytest

import fakes_suites_blackbox as fb

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
SITES_LIST = REPO_ROOT / "tests" / "fixtures" / "cli_observe_loop_sites.json"
HELPER_NAMES = frozenset({"run_cli", "sw", "cli_json"})
_COMPREHENSIONS = (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)
_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)


def _import_aliases(tree: ast.Module) -> dict[str, str]:
    aliases: dict[str, str] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if alias.name in HELPER_NAMES and alias.asname:
                    aliases[alias.asname] = alias.name
    return aliases


def _helper_name(call: ast.Call, aliases: dict[str, str]) -> str | None:
    func = call.func
    if isinstance(func, ast.Name):
        name = aliases.get(func.id, func.id)
    elif isinstance(func, ast.Attribute):
        name = func.attr
    else:
        return None
    return name if name in HELPER_NAMES else None


def _observe_text(call: ast.Call) -> str | None:
    for keyword in call.keywords:
        if keyword.arg == "observe":
            return ast.unparse(keyword.value)
    return None


class _Collector:
    def __init__(self, module: str, aliases: dict[str, str]) -> None:
        self.module = module
        self.aliases = aliases
        self.sites: dict[str, str | None] = {}
        self._ordinals: dict[tuple[str, str], int] = {}

    def scan(self, node: ast.AST, in_loop: bool, scope: tuple[str, ...]) -> None:
        if isinstance(node, (*_FUNCTIONS, ast.ClassDef)):
            for child in ast.iter_child_nodes(node):       # 裝飾器、預設值只求值一次；本體另起範圍
                self.scan(child, False, (*scope, node.name))
            return
        if isinstance(node, ast.Lambda):
            self.scan(node.body, False, scope)
            return
        if isinstance(node, ast.Call):
            self._record(node, in_loop, scope)
        if isinstance(node, (ast.For, ast.AsyncFor)):
            self.scan(node.target, in_loop, scope)
            self.scan(node.iter, in_loop, scope)
            for statement in node.body:
                self.scan(statement, True, scope)
            for statement in node.orelse:
                self.scan(statement, in_loop, scope)
            return
        if isinstance(node, ast.While):
            self.scan(node.test, True, scope)
            for statement in node.body:
                self.scan(statement, True, scope)
            for statement in node.orelse:
                self.scan(statement, in_loop, scope)
            return
        if isinstance(node, _COMPREHENSIONS):
            for index, generator in enumerate(node.generators):
                self.scan(generator.iter, in_loop if index == 0 else True, scope)
                self.scan(generator.target, True, scope)
                for condition in generator.ifs:
                    self.scan(condition, True, scope)
            for part in (("key", "value") if isinstance(node, ast.DictComp) else ("elt",)):
                self.scan(getattr(node, part), True, scope)
            return
        for child in ast.iter_child_nodes(node):
            self.scan(child, in_loop, scope)

    def _record(self, call: ast.Call, in_loop: bool, scope: tuple[str, ...]) -> None:
        name = _helper_name(call, self.aliases)
        if name is None or not in_loop:
            return
        qualname = ".".join(scope) or "<module>"
        ordinal = self._ordinals.get((qualname, name), 0)
        self._ordinals[(qualname, name)] = ordinal + 1
        self.sites[f"{self.module}::{qualname}::{name}#{ordinal}"] = _observe_text(call)


def _scan_module(rel: str) -> dict[str, str | None]:
    tree = ast.parse((REPO_ROOT / rel).read_text(encoding="utf-8"), filename=rel)
    collector = _Collector(rel, _import_aliases(tree))
    collector.scan(tree, False, ())
    return collector.sites


def _selected_modules() -> list[str]:
    ids = fb.blackbox_case_ids()
    assert len(ids) == 57, "選定的 contract-blackbox 案數必須是 57（T1 鎖的 Linux L1.5 出口）"
    return sorted({fb.source_ref_of(case_id).split("::", 1)[0] for case_id in ids})


def _load_listed() -> dict[str, Any] | str:
    if not SITES_LIST.is_file():
        return f"PR 附的清單不存在：{SITES_LIST.relative_to(REPO_ROOT).as_posix()}"
    try:
        document = json.loads(SITES_LIST.read_text(encoding="utf-8"))
    except ValueError as exc:
        return f"PR 附的清單不是合法 JSON：{type(exc).__name__}"
    if (not isinstance(document, dict) or document.get("schema_version") != 1
            or not isinstance(document.get("sites"), dict)):
        return "PR 附的清單格式不符：須為 {\"schema_version\": 1, \"sites\": {<位置>: \"True\"|\"False\"}}"
    return document["sites"]


def test_cli_observation_loop_call_sites_explicit():
    modules = _selected_modules()
    sites: dict[str, str | None] = {}
    for rel in modules:
        assert (REPO_ROOT / rel).is_file(), rel
        sites.update(_scan_module(rel))

    problems: list[str] = []
    implicit = sorted(key for key, value in sites.items() if value is None)
    if implicit:
        problems.append(f"{len(implicit)} 處迴圈內呼叫 helper 沒有明示 observe= 關鍵字：{implicit}")
    not_literal = sorted(key for key, value in sites.items() if value is not None and value not in {"True", "False"})
    if not_literal:
        problems.append(f"observe= 必須是 True 或 False 字面值：{not_literal}")

    listed = _load_listed()
    if isinstance(listed, str):
        problems.append(listed)
    else:
        explicit = {key: value for key, value in sites.items() if value is not None}
        missing = sorted(set(explicit) - set(listed))
        extra = sorted(set(listed) - set(explicit))
        changed = sorted(key for key in set(explicit) & set(listed) if explicit[key] != listed[key])
        if missing or extra or changed:
            problems.append(f"掃描結果與 PR 附的清單不全等：清單缺 {missing}；清單多出 {extra}；值不同 {changed}")
    assert not problems, "\n".join(problems)
