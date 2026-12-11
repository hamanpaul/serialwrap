# tests/test_stage3_cli_observe_indirect.py
"""P9-T5B 子 PR 5B-2 第 2 輪：間接呼叫 CLI 的輪詢也必須明示 ``observe``（審查 STAGE3-81fd77b-1）。

design-newwork §7.2(1)：輪詢只依明確參數排除，不從內容猜；``observe`` 的語意是「此呼叫是否為 A/B 比較觀測」。
``tests/test_stage3_cli_observe_sites.py`` 只掃「迴圈內直接呼叫 4 個 helper」的位置；選定 57 案還有大量經
包裝函式（``_consoles``、``_row``、``P7Rig.cli``……）或 lambda／巢狀函式的輪詢，次數取決於時序或 I/O 分段，
預設記錄會讓兩側 ``call_count`` 產生假差異。本檔補上：

1. 動態：以替身實跑 ``sc16-console-line-reject-log``（``test_line_overflow_warning``），PTY 短寫上限 4096 與
   2048 位元組時，記錄的觀測序列必須相同且非空（修前分別為 6 與 10 筆）；同檔記憶體測試的替身仍可執行；
2. 靜態 lint：選定 57 案的測試函式（含其遞移呼叫的本地函式）中，在迴圈、lambda、巢狀函式內呼叫
   「會產生 CLI 觀測」的名稱都必須明示 ``observe=``，結果與 ``tests/fixtures/cli_observe_indirect_sites.json``
   全等；被傳 ``observe`` 的包裝函式必須有 keyword-only ``observe``，且把它往下傳給每個 CLI 呼叫。

「會產生 CLI 觀測」的名稱：
- 4 個 helper：``run_cli``（``bb_harness``／``bb_l15``）、``sw``（``Slice21Daemon``）、``cli_json``（``bb_p7``）；
- harness 包裝：``cli``（``P7Rig``、``SwEnv``）、``_session``（``Slice21Daemon``）、``_session_row``（``bb_p7``）；
  ``wal_records`` 只有 ``P7Rig`` 經 CLI ``log tail-raw``（接收者名稱為 ``p7``），``Slice21Daemon``／``SwEnv`` 直接讀檔；
- 本地包裝：模組層非 ``test_*`` 函式，本體（遞移）呼叫上述名稱者。

判定規則（清單由非實作者審閱）：次數取決於時序的呼叫（deadline 迴圈、``wait_for`` 的 lambda、依 I/O 分段
次數的迴圈）一律 ``observe=False``；固定次數的呼叫（固定次數迴圈、只執行一次的 thread／巢狀函式）為 True；
包裝函式內部傳遞 ``observe=observe``。
"""
from __future__ import annotations

import ast
import importlib
import json
import os
import sys
from pathlib import Path
from typing import Any

import pytest

import fakes_suites_blackbox as fb

REPO_ROOT = Path(__file__).resolve().parents[1]
BLACKBOX = REPO_ROOT / "tests" / "contract_blackbox"
SITES_LIST = REPO_ROOT / "tests" / "fixtures" / "cli_observe_indirect_sites.json"
DIRECT_HELPERS = frozenset({"run_cli", "sw", "cli_json"})
HARNESS_WRAPPERS = frozenset({"cli", "_session", "_session_row"})
P7_ONLY = {"wal_records": "p7"}
# harness 包裝的定義位置：(檔案, 類別或 None, 函式)；必須有 keyword-only observe（預設 True）並往下傳。
HARNESS_DEFS = (
    ("tests/contract_blackbox/bb_p7.py", "P7Rig", "cli"),
    ("tests/contract_blackbox/bb_p7.py", "P7Rig", "wal_records"),
    ("tests/contract_blackbox/bb_p7.py", None, "_session_row"),
    ("tests/contract_blackbox/p8_fixtures.py", "SwEnv", "cli"),
    ("tests/contract_blackbox/slice21/harness.py", "Slice21Daemon", "_session"),
)
_COMPREHENSIONS = (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)
_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)


# ---------------------------------------------------------------- 共用：AST


def _observe_kw(call: ast.Call) -> str | None:
    for keyword in call.keywords:
        if keyword.arg == "observe":
            return ast.unparse(keyword.value)
    return None


def _call_name(call: ast.Call, local_wrappers: set[str]) -> str | None:
    func = call.func
    if isinstance(func, ast.Name):
        name = func.id
        if name in DIRECT_HELPERS or name in HARNESS_WRAPPERS or name in local_wrappers:
            return name
        return None
    if isinstance(func, ast.Attribute):
        name = func.attr
        if name in DIRECT_HELPERS or name in HARNESS_WRAPPERS:
            return name
        receiver = P7_ONLY.get(name)
        if receiver is not None and isinstance(func.value, ast.Name) and func.value.id == receiver:
            return name
    return None


def _module_functions(tree: ast.Module) -> dict[str, ast.FunctionDef]:
    return {node.name: node for node in tree.body if isinstance(node, _FUNCTIONS)}


def _local_wrappers(functions: dict[str, ast.FunctionDef]) -> set[str]:
    wrappers: set[str] = set()
    changed = True
    while changed:
        changed = False
        for name, node in functions.items():
            if name in wrappers or name.startswith("test_"):
                continue
            if any(isinstance(sub, ast.Call) and _call_name(sub, wrappers) for sub in ast.walk(node)):
                wrappers.add(name)
                changed = True
    return wrappers


def _kwonly_observe_default(node: ast.FunctionDef) -> str | None:
    """回傳 keyword-only ``observe`` 的預設值原始碼；沒有此參數時回傳 None。"""
    args = node.args
    for arg, default in zip(args.kwonlyargs, args.kw_defaults):
        if arg.arg == "observe":
            return "<required>" if default is None else ast.unparse(default)
    return None


class _SiteCollector:
    """在迴圈、lambda、巢狀函式內的 CLI 呼叫位置（迴圈範圍與既有 lint 相同）。"""

    def __init__(self, module: str, wrappers: set[str]) -> None:
        self.module = module
        self.wrappers = wrappers
        self.sites: dict[str, str | None] = {}
        self._ordinals: dict[tuple[str, str], int] = {}

    def scan_function(self, node: ast.FunctionDef) -> None:
        for child in node.body:
            self._scan(child, False, (node.name,))

    def _scan(self, node: ast.AST, repeat: bool, scope: tuple[str, ...]) -> None:
        if isinstance(node, _FUNCTIONS):
            for child in node.body:                     # 巢狀函式：呼叫次數由呼叫者決定，視同重複範圍
                self._scan(child, True, (*scope, node.name))
            return
        if isinstance(node, ast.Lambda):
            self._scan(node.body, True, scope)
            return
        if isinstance(node, ast.Call):
            self._record(node, repeat, scope)
        if isinstance(node, (ast.For, ast.AsyncFor)):
            self._scan(node.target, repeat, scope)
            self._scan(node.iter, repeat, scope)
            for statement in node.body:
                self._scan(statement, True, scope)
            for statement in node.orelse:
                self._scan(statement, repeat, scope)
            return
        if isinstance(node, ast.While):
            self._scan(node.test, True, scope)
            for statement in node.body:
                self._scan(statement, True, scope)
            for statement in node.orelse:
                self._scan(statement, repeat, scope)
            return
        if isinstance(node, _COMPREHENSIONS):
            for index, generator in enumerate(node.generators):
                self._scan(generator.iter, repeat if index == 0 else True, scope)
                self._scan(generator.target, True, scope)
                for condition in generator.ifs:
                    self._scan(condition, True, scope)
            for part in (("key", "value") if isinstance(node, ast.DictComp) else ("elt",)):
                self._scan(getattr(node, part), True, scope)
            return
        for child in ast.iter_child_nodes(node):
            self._scan(child, repeat, scope)

    def _record(self, call: ast.Call, repeat: bool, scope: tuple[str, ...]) -> None:
        name = _call_name(call, self.wrappers)
        if name is None or not repeat:
            return
        qualname = ".".join(scope)
        ordinal = self._ordinals.get((qualname, name), 0)
        self._ordinals[(qualname, name)] = ordinal + 1
        self.sites[f"{self.module}::{qualname}::{name}#{ordinal}"] = _observe_kw(call)


def _selected() -> dict[str, set[str]]:
    ids = fb.blackbox_case_ids()
    assert len(ids) == 57, "選定的 contract-blackbox 案數必須是 57（T1 鎖的 Linux L1.5 出口）"
    out: dict[str, set[str]] = {}
    for case_id in ids:
        module, _, function = fb.source_ref_of(case_id).partition("::")
        out.setdefault(module, set()).add(function.split("[", 1)[0])
    return out


def _scope(functions: dict[str, ast.FunctionDef], roots: set[str]) -> list[str]:
    """選定測試函式加上它們遞移參照的模組層函式。"""
    seen: set[str] = set()
    todo = sorted(roots)
    while todo:
        name = todo.pop()
        if name in seen or name not in functions:
            continue
        seen.add(name)
        for sub in ast.walk(functions[name]):
            if isinstance(sub, ast.Name) and sub.id in functions and sub.id not in seen:
                todo.append(sub.id)
    return sorted(seen)


def _scan_module(rel: str, roots: set[str]) -> tuple[dict[str, str | None], list[str]]:
    tree = ast.parse((REPO_ROOT / rel).read_text(encoding="utf-8"), filename=rel)
    functions = _module_functions(tree)
    wrappers = _local_wrappers(functions)
    collector = _SiteCollector(rel, wrappers)
    problems: list[str] = []
    for name in _scope(functions, roots):
        collector.scan_function(functions[name])
    # 被傳 observe 的本地包裝必須接受 keyword-only observe；接受 observe 的包裝必須往下傳給每個 CLI 呼叫。
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call) or _observe_kw(node) is None:
            continue
        name = _call_name(node, wrappers)
        if name in wrappers and _kwonly_observe_default(functions[name]) is None:
            problems.append(f"{rel}::{name} 被傳 observe= 但沒有 keyword-only observe 參數")
    for name in sorted(wrappers):
        default = _kwonly_observe_default(functions[name])
        if default is None:
            continue
        if default != "True":
            problems.append(f"{rel}::{name} 的 observe 預設值必須是 True：{default}")
        for sub in ast.walk(functions[name]):
            if isinstance(sub, ast.Call) and _call_name(sub, wrappers) and _observe_kw(sub) is None:
                problems.append(f"{rel}::{name} 內的 CLI 呼叫（第 {sub.lineno} 行）沒有傳遞 observe")
    return collector.sites, problems


def _harness_problems() -> list[str]:
    problems: list[str] = []
    for rel, cls, function in HARNESS_DEFS:
        tree = ast.parse((REPO_ROOT / rel).read_text(encoding="utf-8"), filename=rel)
        body = tree.body
        if cls is not None:
            body = next((node.body for node in tree.body if isinstance(node, ast.ClassDef) and node.name == cls), [])
        node = next((item for item in body if isinstance(item, _FUNCTIONS) and item.name == function), None)
        where = f"{rel}::{cls + '.' if cls else ''}{function}"
        if node is None:
            problems.append(f"{where} 不存在")
            continue
        if _kwonly_observe_default(node) != "True":
            problems.append(f"{where} 必須有 keyword-only observe，預設 True")
            continue
        for sub in ast.walk(node):
            if isinstance(sub, ast.Call) and _call_name(sub, set()) and _observe_kw(sub) != "observe":
                problems.append(f"{where} 內的 CLI 呼叫（第 {sub.lineno} 行）必須傳 observe=observe")
    return problems


def _load_listed() -> dict[str, Any] | str:
    if not SITES_LIST.is_file():
        return f"PR 附的清單不存在：{SITES_LIST.relative_to(REPO_ROOT).as_posix()}"
    try:
        document = json.loads(SITES_LIST.read_text(encoding="utf-8"))
    except ValueError as exc:
        return f"PR 附的清單不是合法 JSON：{type(exc).__name__}"
    if (not isinstance(document, dict) or document.get("schema_version") != 1
            or not isinstance(document.get("sites"), dict)):
        return "PR 附的清單格式不符：須為 {\"schema_version\": 1, \"sites\": {<位置>: <observe 原始碼>}}"
    return document["sites"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_cli_observation_indirect_call_sites_explicit():
    sites: dict[str, str | None] = {}
    problems: list[str] = []
    for rel, roots in sorted(_selected().items()):
        assert (REPO_ROOT / rel).is_file(), rel
        found, module_problems = _scan_module(rel, roots)
        sites.update(found)
        problems.extend(module_problems)
    problems.extend(_harness_problems())
    implicit = sorted(key for key, value in sites.items() if value is None)
    if implicit:
        problems.append(f"{len(implicit)} 處迴圈／lambda／巢狀函式內的 CLI 呼叫沒有明示 observe=：{implicit}")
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


# ---------------------------------------------------------------- 動態：sc16 的觀測序列不隨短寫分段改變


def _console_pty(monkeypatch: pytest.MonkeyPatch) -> Any:
    monkeypatch.syspath_prepend(str(BLACKBOX))
    return importlib.import_module("slice22.test_console_pty")


class _RecordingDaemon:
    """只記錄 ``sw`` 的 argv 與 observe；其他介面回固定值（與同檔記憶體測試的替身相同形狀）。"""

    def __init__(self) -> None:
        self.calls: list[tuple[tuple[str, ...], bool]] = []
        self.attach_count = 0

    def rpc(self, method: str, _params: dict) -> dict:
        if method == "session.console_attach":
            self.attach_count += 1
            return {"ok": True, "client_id": f"client-{self.attach_count}", "vtty": f"/dev/pts/{self.attach_count}"}
        return {"ok": True}

    def sw(self, *args: str, timeout: float = 30.0, observe: bool = True) -> dict:
        self.calls.append((tuple(args), observe))
        if args[:2] == ("session", "console-list"):
            return {"ok": True, "consoles": [{"client_id": "client-2", "interactive_owner": False}]}
        raise AssertionError(f"非預期的 CLI 呼叫：{args!r}")

    def _stderr_tail(self, _limit: int | None = None) -> str:
        return "client-2 overflow warning"

    def wal_records(self) -> list[dict]:
        return []


class _SilentTarget:
    def written(self, _wait_s: float = 0.0) -> bytes:
        return b""


def _observed_line_overflow(monkeypatch: pytest.MonkeyPatch, module: Any, cap: int) -> list[tuple[str, ...]]:
    daemon = _RecordingDaemon()
    opened = iter((51, 52))
    real_write = os.write
    real_close = os.close
    writes: list[int] = []

    def short_write(fd: int, payload: Any) -> int:
        if fd == 52:
            count = min(len(payload), cap)
            writes.append(count)
            return count
        return real_write(fd, payload)

    def fake_close(fd: int) -> None:
        if fd not in (51, 52):
            real_close(fd)

    with monkeypatch.context() as patch:
        patch.setattr(module, "open_vtty", lambda _path: next(opened))
        patch.setattr(module, "read_until", lambda *_args, **_kwargs: b"")
        patch.setattr(module, "wait_rx_contains", lambda *_args, **_kwargs: False)
        patch.setattr(module, "wait_for", lambda predicate, *_args, **_kwargs: predicate())
        patch.setattr(module.os, "write", short_write)
        patch.setattr(module.os, "close", fake_close)
        module.test_line_overflow_warning((daemon, _SilentTarget()))
    assert sum(writes) == 16391 and max(writes) <= cap, writes
    return [args for args, observe in daemon.calls if observe]


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.filterwarnings("ignore::pytest.PytestUnknownMarkWarning")   # cap_posix_pty 由黑箱 conftest 註冊
def test_line_overflow_observations_do_not_depend_on_short_writes(monkeypatch, capsys):
    module = _console_pty(monkeypatch)
    wide = _observed_line_overflow(monkeypatch, module, 4096)
    narrow = _observed_line_overflow(monkeypatch, module, 2048)
    capsys.readouterr()
    assert wide == narrow, f"PTY 短寫分段不同時觀測序列不得改變：4096→{len(wide)} 筆，2048→{len(narrow)} 筆"
    assert wide, "固定位置的 console-list 觀測必須保留，否則本案變成零觀測案"


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.filterwarnings("ignore::pytest.PytestUnknownMarkWarning")   # cap_posix_pty 由黑箱 conftest 註冊
def test_line_overflow_in_file_fake_still_runs(monkeypatch, capsys):
    """同檔 ``test_line_overflow_owner_change_keeps_full_diagnostics`` 以單參數替身換掉 ``_consoles``；
    呼叫處加上 ``observe=`` 後替身必須仍可執行（凍結契約檔不得實跑，故在此以記憶體方式執行）。"""
    module = _console_pty(monkeypatch)
    module.test_line_overflow_owner_change_keeps_full_diagnostics(monkeypatch, capsys)
