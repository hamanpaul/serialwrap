"""守門測試：``tests/`` 內不得新增短的實時等待上限（v053 裁決「測試的決定性」第 1、2 點）。

解析得到 3 秒以下的下列寫法，都必須登記在允許清單並附理由，否則失敗：

* ``X.wait(n)``／``join``／``wait_for``／``acquire``／``result``／``get``／``communicate``，
  以及產品的有界等待 ``finish_drain``／``join_reprobe_workers``／``flush_for_test``，
  不論寫在 ``assert``、``self.assertTrue``、``ok = …``、``if not …`` 或單獨一行；
* 名稱含 wait／join 或以 ``recv_until``／``read_until`` 結尾的輔助函式帶 ``timeout``／``deadline``
  參數（關鍵字，或同檔、``tests/`` 內匯入模組所定義的位置參數）；
* ``time.monotonic() + n``（或 ``t0 = time.monotonic()`` 之後的 ``t0 + n``）這類期限、
  ``while time.monotonic() - t0 < n``，以及 ``for _ in range(k)``／``range(a, b)`` 內
  ``sleep(x)``／``wait(x)`` 的次數限時輪詢；
* 產品的有界等待 ``wait_for_regex``（逾時為第 2 個位置參數）與 ``wait_for_regex_from``（第 3 個），
  以及 ``subprocess.run``／``check_output``／``call``／``check_call`` 的 ``timeout=``。

常數解析涵蓋字面值、模組與函式內常數、參數預設值、類別屬性與 ``self.x`` 賦值、``tests/`` 內模組的
匯入（含 ``from tests import wait_limits`` 這種子模組匯入）與四則運算；賦值含串接（``a = b = 1.0``）與等長 tuple／list 解包。名稱依 Python 作用域解析：
巢狀函式的區域變數不影響外層、類別屬性在方法內只能經 ``self.``／``cls.``／類別名取得；同一作用域
多次賦值（含參數預設值後重新賦值）取解析得到的最小值（``acquire`` 的 ``-1`` 視為不設限）。
解析不到的值（產品常數、執行期變數、函式呼叫與條件運算式的結果、迴圈變數、``+=``）不在本守門
範圍；socket／``select`` 的 I/O 逾時亦同。
結構性豁免只有輪詢間隔：``while`` 條件內的等待、``while`` 迴圈內只做 ``break``／``return``／
``continue`` 的 ``if stop.wait(n):``；``for _ in range(k)`` 輪詢內的等待改以整個迴圈的總預算判定。

本檔只讀原始碼 AST，不啟動任何行程。
"""
from __future__ import annotations

import ast
import collections
import functools
import re
from pathlib import Path
from typing import NamedTuple

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

LIMIT_S = 3.0
TESTS_ROOT = Path(__file__).resolve().parent
#: Stage 3 凍結清單釘住整棵樹，只能以逐檔筆數記帳（見 ``FROZEN_COUNTS``）。
FROZEN_PREFIX = "contract_blackbox/"

#: 方法名稱 → 逾時在位置參數中的索引。
_METHODS = {"wait": 0, "join": 0, "result": 0, "wait_for": 1, "acquire": 1, "get": 1, "communicate": 1,
            "finish_drain": 0, "join_reprobe_workers": 0, "flush_for_test": 0,
            "wait_for_regex": 1, "wait_for_regex_from": 2}
#: ``subprocess`` 的等待函式：逾時只能以 ``timeout=`` 關鍵字傳入。
_SUBPROCESS_WAITS = {"run", "check_output", "call", "check_call"}
#: 逾時之後還可以帶其他位置參數的方法；其餘要求引數個數剛好（避免把 ``str.join`` 之類誤判）。
_EXTRA_ARGS_OK = {"finish_drain"}
_HELPER_NAME = re.compile(r"(^|_)(wait|join)|(^|_)(recv|read)_until$", re.IGNORECASE)
_TIMEOUT_NAME = re.compile(r"timeout|deadline", re.IGNORECASE)
_CLOCKS = {"monotonic", "time", "perf_counter"}


class Site(NamedTuple):
    path: str
    line: int
    scope: str
    code: str


def _value(node: ast.expr | None, env: dict[str, float]) -> float | None:
    """常數運算式的值；解析不到回 ``None``。"""
    if isinstance(node, ast.Constant):
        if isinstance(node.value, (int, float)) and not isinstance(node.value, bool):
            return float(node.value)
        return None
    if isinstance(node, (ast.Name, ast.Attribute)):
        return env.get(ast.unparse(node))
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        inner = _value(node.operand, env)
        return None if inner is None else -inner
    if isinstance(node, ast.BinOp):
        left, right = _value(node.left, env), _value(node.right, env)
        if left is None or right is None:
            return None
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Div) and right:
            return left / right
    return None


#: 另開作用域的節點：裡面綁定的名稱不屬於外層。
_SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda,
           ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)


def _scope_nodes(statements: list[ast.stmt]):
    """依原始碼順序走訪目前作用域的節點（含迴圈與分支內，不進入巢狀作用域）。"""
    for node in statements:
        if not isinstance(node, _SCOPES):
            yield node
            yield from _scope_nodes(list(ast.iter_child_nodes(node)))


def _bound_names(statements: list[ast.stmt]) -> set[str]:
    """本作用域綁定的區域名稱（``global``／``nonlocal`` 宣告者除外）。"""
    nodes = list(_scope_nodes(statements))
    declared = {name for node in nodes if isinstance(node, (ast.Global, ast.Nonlocal)) for name in node.names}
    return {node.id for node in nodes if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store)} - declared


def _pairs(target: ast.expr, value: ast.expr):
    """賦值目標與對應的值運算式；tuple／list 解包只在兩邊等長時逐一對應。"""
    if not isinstance(target, (ast.Tuple, ast.List)):
        yield target, value
    elif (isinstance(value, (ast.Tuple, ast.List)) and len(value.elts) == len(target.elts)
          and not any(isinstance(item, ast.Starred) for item in (*target.elts, *value.elts))):
        for inner_target, inner_value in zip(target.elts, value.elts):
            yield from _pairs(inner_target, inner_value)


def _bindings(node: ast.AST):
    if isinstance(node, ast.Assign):
        for target in node.targets:
            yield from _pairs(target, node.value)
    elif isinstance(node, ast.AnnAssign) and node.value is not None:
        yield node.target, node.value


def _shorter(first: float, second: float) -> float:
    """取較短的上限；負值（``Lock.acquire`` 的 ``-1`` 表示不設限）不蓋掉非負值。"""
    finite = [number for number in (first, second) if number >= 0]
    return min(finite) if finite else min(first, second)


def _assigned(statements: list[ast.stmt], env: dict[str, float], seeds: dict[str, float] | None = None) -> set[str]:
    """把本作用域的常數賦值寫進 ``env``；同名多次賦值（含 ``seeds`` 的參數預設值）取最小值。

    回傳有解析到值的名稱。
    """
    local = dict(seeds or {})
    env.update(local)
    for node in _scope_nodes(statements):
        # 右側先全部求值再賦值（``a, b = b, a``）
        for target, number in [(t, _value(v, env)) for t, v in _bindings(node)]:
            if number is not None and isinstance(target, ast.Name):
                local[target.id] = env[target.id] = _shorter(number, local.get(target.id, number))
    return set(local)


def _instance_attributes(methods: list[ast.stmt], env: dict[str, float]) -> dict[str, float]:
    """各方法內 ``self.x = 常數`` 的值；多處賦值取最小值。

    ``env`` 是方法看得到的名稱（模組層常數與已加前綴的類別屬性，不含裸名類別屬性）；
    同一批 ``self.a = 1.0; self.b = self.a`` 以已解析的 ``out`` 回頭求值。
    """
    out: dict[str, float] = {}
    for method in methods:
        if not isinstance(method, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        for node in _scope_nodes(method.body):
            for target, value in _bindings(node):
                number = _value(value, {**env, **out})
                if (number is not None and isinstance(target, ast.Attribute)
                        and isinstance(target.value, ast.Name) and target.value.id == "self"):
                    key = f"self.{target.attr}"
                    out[key] = _shorter(number, out.get(key, number))
    return out


@functools.lru_cache(maxsize=None)
def _module_constants(root: Path, module: str) -> dict[str, float]:
    """``tests/`` 內模組的模組層常數（供匯入解析）。"""
    name = module.removeprefix("tests.").replace(".", "/")
    path = root / f"{name}.py"
    env: dict[str, float] = {}
    if path.is_file():
        _assigned(ast.parse(path.read_text(encoding="utf-8")).body, env)
    return env


@functools.lru_cache(maxsize=None)
def _module_signatures(root: Path, module: str) -> dict[str, list[str]]:
    """``tests/`` 內模組的函式位置參數（供匯入的輔助函式解析位置傳入的逾時）。"""
    name = module.removeprefix("tests.").replace(".", "/")
    path = root / f"{name}.py"
    if not path.is_file():
        return {}
    return _local_signatures(ast.parse(path.read_text(encoding="utf-8")))


def _imported_signatures(tree: ast.Module, root: Path) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module:
            signatures = _module_signatures(root, node.module)
            for alias in node.names:
                if alias.name in signatures:
                    out[alias.asname or alias.name] = signatures[alias.name]
                else:  # ``from tests import wait_limits``：alias 本身是子模組
                    for key, names in _module_signatures(root, f"{node.module}.{alias.name}").items():
                        out.setdefault(key, names)
        elif isinstance(node, ast.Import):
            for alias in node.names:
                for key, names in _module_signatures(root, alias.name).items():
                    out.setdefault(key, names)
    return out


def _module_env(tree: ast.Module, root: Path) -> dict[str, float]:
    env: dict[str, float] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module:
            constants = _module_constants(root, node.module)
            for alias in node.names:
                if alias.name in constants:
                    env[alias.asname or alias.name] = constants[alias.name]
                else:  # ``from tests import wait_limits``：alias 本身是子模組
                    for key, number in _module_constants(root, f"{node.module}.{alias.name}").items():
                        env[f"{alias.asname or alias.name}.{key}"] = number
        elif isinstance(node, ast.Import):
            for alias in node.names:
                for key, number in _module_constants(root, alias.name).items():
                    env[f"{alias.asname or alias.name}.{key}"] = number
    _assigned(tree.body, env)
    return env


def _local_signatures(tree: ast.Module) -> dict[str, list[str]]:
    """同檔函式的位置參數名稱（方法去掉 ``self``／``cls``），供位置傳入的逾時對照。"""
    out: dict[str, list[str]] = {}
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            names = [arg.arg for arg in (*node.args.posonlyargs, *node.args.args)]
            if names[:1] in (["self"], ["cls"]):
                names = names[1:]
            out[node.name] = names
    return out


def _call_timeout(call: ast.Call, env: dict[str, float], signatures: dict[str, list[str]]) -> float | None:
    """這個呼叫若是等待，回傳它的上限秒數。"""
    seconds = _requested_timeout(call, env, signatures)
    func = call.func
    if seconds == -1 and isinstance(func, ast.Attribute) and func.attr == "acquire":
        return None  # ``Lock.acquire`` 的 -1 是不設限
    return seconds


def _requested_timeout(call: ast.Call, env: dict[str, float], signatures: dict[str, list[str]]) -> float | None:
    """呼叫式寫的逾時值（尚未解讀哨兵值）。"""
    func = call.func
    name = func.attr if isinstance(func, ast.Attribute) else func.id if isinstance(func, ast.Name) else ""
    keywords = {kw.arg: kw.value for kw in call.keywords if kw.arg}
    if (isinstance(func, ast.Attribute) and name in _SUBPROCESS_WAITS
            and isinstance(func.value, ast.Name) and func.value.id == "subprocess"):
        return _value(keywords["timeout"], env) if "timeout" in keywords else None
    if isinstance(func, ast.Attribute) and name in _METHODS:
        for key in ("timeout", "timeout_s", "timeout_sec"):
            if key in keywords:
                return _value(keywords[key], env)
        index = _METHODS[name]
        if name == "wait" and len(call.args) == 2:  # concurrent.futures.wait(fs, timeout)
            index = 1
        if name == "get" and not (call.args and isinstance(call.args[0], ast.Constant)
                                  and isinstance(call.args[0].value, bool)):
            return None  # dict.get(key, default) 不是等待
        exact = len(call.args) == index + 1
        if exact or (name in _EXTRA_ARGS_OK and len(call.args) > index):
            return _value(call.args[index], env)
        return None
    if not _HELPER_NAME.search(name):
        return None
    for key, value in keywords.items():
        if _TIMEOUT_NAME.search(key):
            return _value(value, env)
    for param, value in zip(signatures.get(name, []), call.args):
        if _TIMEOUT_NAME.search(param):
            return _value(value, env)
    return None


_NESTED = (ast.For, ast.AsyncFor, ast.While, ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)


def _own_nodes(node: ast.AST):
    """走訪屬於目前這一層迴圈的節點（不進入巢狀迴圈與巢狀函式）。"""
    if isinstance(node, _NESTED):
        return
    yield node
    for child in ast.iter_child_nodes(node):
        yield from _own_nodes(child)


def _range_poll(loop: ast.For) -> list[ast.AST] | None:
    """``for _ in range(k)`` 且本層有 ``break``／``return`` 時回傳本層節點，否則 ``None``。"""
    iterator = loop.iter
    if not (isinstance(iterator, ast.Call) and getattr(iterator.func, "id", "") == "range"
            and len(iterator.args) in (1, 2)):
        return None
    inner = [node for stmt in loop.body for node in _own_nodes(stmt)]
    return inner if any(isinstance(node, (ast.Break, ast.Return)) for node in inner) else None


def _pauses(nodes: list[ast.AST]) -> list[ast.Call]:
    """每輪會耗時間的呼叫：``sleep(x)`` 與 ``X.wait(x)``。"""
    return [
        node for node in nodes
        if isinstance(node, ast.Call) and len(node.args) <= 1
        and (getattr(node.func, "attr", "") or getattr(node.func, "id", "")) in {"sleep", "wait"}
        and (node.args or node.keywords)
    ]


def _range_count(iterator: ast.Call, env: dict[str, float]) -> float | None:
    """``range(stop)``／``range(start, stop)`` 的次數；解析不到回 ``None``。"""
    stop = _value(iterator.args[-1], env)
    start = _value(iterator.args[0], env) if len(iterator.args) == 2 else 0.0
    return None if stop is None or start is None else max(stop - start, 0.0)


def _poll_budget(loop: ast.For, env: dict[str, float]) -> float | None:
    """次數限時輪詢的總時間上限。"""
    inner = _range_poll(loop)
    if inner is None:
        return None
    count = _range_count(loop.iter, env)  # type: ignore[arg-type]
    seconds = [_value(call.args[0] if call.args else call.keywords[0].value, env) for call in _pauses(inner)]
    if count is None or not seconds or any(value is None for value in seconds):
        return None
    return count * sum(seconds)  # type: ignore[arg-type]


def _is_clock(node: ast.expr) -> bool:
    if not isinstance(node, ast.Call) or node.args:
        return False
    func = node.func
    return (func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", "")) in _CLOCKS


def _clock_names(nodes) -> set[str]:
    """直接以時鐘呼叫賦值的區域名稱（``t0 = time.monotonic()``）。"""
    return {
        node.targets[0].id for node in nodes
        if isinstance(node, ast.Assign) and len(node.targets) == 1
        and isinstance(node.targets[0], ast.Name) and _is_clock(node.value)
    }


class _Scanner(ast.NodeVisitor):
    def __init__(self, path: str, env: dict[str, float], signatures: dict[str, list[str]]) -> None:
        self.path = path
        self.env = env
        self.signatures = signatures
        self.scope: list[str] = []
        self.polls: set[int] = set()
        self.loops: list[str] = []
        self.clocks: set[str] = set()
        #: 類別本體的裸名常數：只有方法的參數預設值看得到。
        self.class_names: dict[str, float] = {}
        self.sites: list[Site] = []

    def _add(self, node: ast.AST, code: str) -> None:
        self.sites.append(Site(self.path, node.lineno, ".".join(self.scope) or "<module>", code))

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        outer, class_names = dict(self.env), self.class_names
        body_env = dict(self.env)
        self.class_names = {name: body_env[name] for name in _assigned(node.body, body_env)}
        for name, number in self.class_names.items():
            for prefix in ("self.", "cls.", f"{node.name}."):
                self.env[prefix + name] = number
        for key, number in _instance_attributes(node.body, self.env).items():
            self.env[key] = _shorter(number, self.env.get(key, number))
        self.scope.append(node.name)
        self.generic_visit(node)
        self.scope.pop()
        self.env, self.class_names = outer, class_names

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        outer, loops, clocks, class_names = dict(self.env), self.loops, set(self.clocks), self.class_names
        args = node.args
        positional = [*args.posonlyargs, *args.args]
        defaults = [*zip(positional[len(positional) - len(args.defaults):], args.defaults),
                    *zip(args.kwonlyargs, args.kw_defaults)]
        bound = _bound_names(node.body) | {arg.arg for arg in (*positional, *args.kwonlyargs)}
        for name in bound:
            self.env.pop(name, None)
        seeds = {}
        for arg, default in defaults:
            number = _value(default, {**outer, **class_names})
            if number is not None:
                seeds[arg.arg] = number
        _assigned(node.body, self.env, seeds)
        self.clocks = (self.clocks - bound) | _clock_names(_scope_nodes(node.body))
        self.scope.append(node.name)
        self.loops, self.class_names = [], {}
        self.generic_visit(node)
        self.scope.pop()
        self.env, self.loops, self.clocks, self.class_names = outer, loops, clocks, class_names

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_While(self, node: ast.While) -> None:
        self.polls.update(id(n) for n in ast.walk(node.test) if isinstance(n, ast.Call))
        for compare in (n for n in ast.walk(node.test) if isinstance(n, ast.Compare) and len(n.ops) == 1):
            sides = (compare.left, compare.comparators[0])
            if not isinstance(compare.ops[0], (ast.Lt, ast.LtE)):
                sides = sides[::-1]
            elapsed, limit = sides
            if (isinstance(elapsed, ast.BinOp) and isinstance(elapsed.op, ast.Sub)
                    and _is_clock(elapsed.left)):
                seconds = _value(limit, self.env)
                if seconds is not None and seconds <= LIMIT_S:
                    self._add(compare, ast.unparse(compare))
        self.loops.append("while")
        self.generic_visit(node)
        self.loops.pop()

    def visit_For(self, node: ast.For) -> None:
        budget = _poll_budget(node, self.env)
        if budget is not None:
            # 迴圈內的 wait 已計入總預算，不再逐筆判定
            self.polls.update(id(call) for call in _pauses(_range_poll(node) or []))
            if budget <= LIMIT_S:
                self._add(node, f"for {ast.unparse(node.target)} in {ast.unparse(node.iter)}: sleep")
        self.loops.append("for")
        self.generic_visit(node)
        self.loops.pop()

    def visit_If(self, node: ast.If) -> None:
        if (self.loops[-1:] == ["while"] and isinstance(node.test, ast.Call) and len(node.body) == 1
                and not node.orelse and isinstance(node.body[0], (ast.Break, ast.Return, ast.Continue))):
            self.polls.add(id(node.test))
        self.generic_visit(node)

    def visit_Call(self, node: ast.Call) -> None:
        if id(node) not in self.polls:
            timeout = _call_timeout(node, self.env, self.signatures)
            if timeout is not None and timeout <= LIMIT_S:
                self._add(node, ast.unparse(node))
        self.generic_visit(node)

    def visit_BinOp(self, node: ast.BinOp) -> None:
        started = isinstance(node.left, ast.Name) and node.left.id in self.clocks
        if isinstance(node.op, ast.Add) and (_is_clock(node.left) or started):
            seconds = _value(node.right, self.env)
            if seconds is not None and seconds <= LIMIT_S:
                self._add(node, ast.unparse(node))
        self.generic_visit(node)


def scan_source(source: str, path: str, root: Path = TESTS_ROOT) -> list[Site]:
    tree = ast.parse(source)
    signatures = {**_imported_signatures(tree, root), **_local_signatures(tree)}
    scanner = _Scanner(path, _module_env(tree, root), signatures)
    scanner.clocks = _clock_names(_scope_nodes(tree.body))
    scanner.visit(tree)
    return scanner.sites


def scan_tree(root: Path = TESTS_ROOT) -> list[Site]:
    sites: list[Site] = []
    for path in sorted(root.rglob("*.py")):
        sites += scan_source(path.read_text(encoding="utf-8"), path.relative_to(root).as_posix(), root)
    return sites


#: ``(檔案, 函式, 呼叫式) → (次數, 理由)``。鍵不含行號；次數或呼叫式一變就要重新審。
ALLOWED: dict[tuple[str, str, str], tuple[int, str]] = {
    ('test_v053_heap_probe.py', 'test_sampler_times_out_on_partial_dump',
     'wait_dump(final, timeout=0)'):
        (2, '判準正是期限已到時的結果：只有部分檔即逾時、成品已在則立即返回'),
    ('test_v053_heap_probe.py', 'test_sampler_main_missing_dump_fails_and_reaps_daemon',
     'real_wait(path, timeout=0)'):
        (1, '成品永遠不會出現，驗證逾時後的失敗與收尾；加長只會拖慢'),
    ('test_stage0_bridge_drain.py', 'test_finish_drain_deadline_counts_from_begin',
     't0 + 0.3'):
        (1, 'W2：傳給 begin_drain 的期限，判準正是期限自 begin 起算'),
    ('test_stage0_wal_av_sim.py', 'test_native_av_sim_helper_holds_wal_and_writer_completes',
     'time.monotonic() - started < 3.0'):
        (1, '壓力寫入的持續時間（讓輪替與持有窗口重疊），不是等待事件'),
    ('realhw_bridges/test_com_tcp_bridge.py', 'FakeSerial.read',
     'self._incoming.get(timeout=0.02)'):
        (1, '替身序列埠的讀取逾時（模擬 COM read timeout），非等事件'),
    ('test_bench_connect_cli.py', 'test_remember_bench_endpoint_serializes_concurrent_updates_and_preserves_all_entries.gated_load',
     'load_gate.wait(timeout=0.5)'):
        (1, 'W2：正確實作以鎖序列化，雙方到不了 barrier，綠燈路徑本來就逾時'),
    ('test_boot_quiet.py', 'TestRebootRecoveryQuietGate.test_no_probe_inside_quiet_and_probe_after_expiry',
     'time.monotonic() + 0.6'):
        (1, '傳給產品的時間值（quiet window 結束時刻／假 now），非測試等待'),
    ('test_docker_upgrade.py', 'test_wait_daemon_gone_is_bounded_and_reports_leftovers',
     'uc.wait_daemon_gone(uc.daemon_process_tree(proc), [], timeout=0.3, interval=0.05, proc_root=proc)'):
        (1, '受測函式 wait_daemon_gone 的輸入：期望 gone=False 的本來就要到期，期望 gone=True 的第一輪即定案'),
    ('test_docker_upgrade.py', 'test_wait_daemon_gone_pid_reuse_zombie_new_instance_and_socket',
     "uc.wait_daemon_gone({60: '600', 61: '610'}, [], timeout=0.2, proc_root=proc)"):
        (1, '受測函式 wait_daemon_gone 的輸入：期望 gone=False 的本來就要到期，期望 gone=True 的第一輪即定案'),
    ('test_docker_upgrade.py', 'test_wait_daemon_gone_pid_reuse_zombie_new_instance_and_socket',
     "uc.wait_daemon_gone({60: '600'}, [], timeout=0.2, proc_root=proc)"):
        (1, '受測函式 wait_daemon_gone 的輸入：期望 gone=False 的本來就要到期，期望 gone=True 的第一輪即定案'),
    ('test_docker_upgrade.py', 'test_wait_daemon_gone_pid_reuse_zombie_new_instance_and_socket',
     'uc.wait_daemon_gone({}, [str(left)], timeout=0.2, proc_root=proc)'):
        (1, '受測函式 wait_daemon_gone 的輸入：期望 gone=False 的本來就要到期，期望 gone=True 的第一輪即定案'),
    ('test_docker_upgrade.py', 'test_wait_daemon_gone_waits_for_delayed_exit_of_tree_and_socket',
     'uc.wait_daemon_gone(before, [str(sock)], timeout=0.2, proc_root=proc)'):
        (1, '受測函式 wait_daemon_gone 的輸入：期望 gone=False 的本來就要到期，期望 gone=True 的第一輪即定案'),
    ('test_functest_harness.py', '_NonAtomicAppend.write',
     'self._barrier.wait(timeout=0.5)'):
        (1, 'W2：正確實作以鎖序列化，雙方到不了 barrier，綠燈路徑本來就逾時'),
    ('test_functest_windows_wiring.py', 'test_windows_wait_endpoint_tcp_probe',
     'h.wait_endpoint(timeout_s=0.2)'):
        (1, '端點已關閉，本來就要逾時'),
    ('test_realhw_longrun_sources.py', 'test_longrun_worker_join_timeout_is_recorded',
     'longrun._join_workers([thread], elog, timeout_s=0.01)'):
        (1, '受測函式 _join_workers 的輸入：被卡住的 worker 本來就要逾時'),
    ('test_regression_harness.py', 'test_throwaway_wait_reaps_daemon_and_ignores_zombie_group_members',
     'daemon.wait_for_exit(timeout_s=0.75, proc_root=proc_root)'):
        (2, '假行程；0.75 是被斷言的輸入值，仍有存活成員那次本來就要到期'),
    ('test_rust_no_onefile_private_tmp.py', 'test_private_tmp_ignores_activity_outside_namespace.writer',
     'stop.wait(0.005)'):
        (1, '背景寫檔執行緒的節流間隔，非等事件'),
    ('test_serial_port.py', '_drain_sock',
     'time.monotonic() + deadline_s'):
        (1, '收掉殘留位元組的排空視窗，不是等某個事件'),
    ('test_stage0_bridge_drain.py', 'test_finish_drain_deadline_counts_from_begin',
     'bridge.finish_drain(1.0, on_late_receipt=lambda rc: (late.append(rc), got_late.set()))'):
        (1, 'W2：期限自 begin_drain 起算，判準正是這個 1.0 秒不得生效'),
    ('test_stage0_bridge_drain.py', 'test_inflight_write_delays_receipt_until_converged',
     'bridge.finish_drain(0.1, on_late_receipt=lambda rc: (late.append(rc), got_late.set()))'):
        (1, 'W2：寫入仍卡住，本來就要逾時回 None'),
    ('test_stage0_bridge_drain.py', 'test_late_receipt_callback_survives_restart_race',
     'bridge.finish_drain(0.02, on_late_receipt=lambda receipt: (late_receipts.append(receipt), callback_done.set()))'):
        (1, 'W2：寫入仍卡住，本來就要逾時回 None'),
    ('test_stage0_f12_oracle.py', '_wait',
     'wo.wait_for_marker(cursor, marker=marker, cmd_id=cmd_id, timeout_s=timeout_s, allow_reset=allow_reset, sleep=clock.sleep, monotonic=clock.monotonic)'):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_f12_oracle.py', 'test_background_noise_is_not_enough',
     "wo.wait_for_marker(cur, marker=b'MARKER_9', cmd_id='c9', timeout_s=1.0, sleep=lambda s: t.__setitem__(0, t[0] + s), monotonic=lambda: t[0])"):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_f12_oracle.py', 'test_corrupt_crc_fails',
     "wo.wait_for_marker(cur, marker=b'MARKER_1', cmd_id='c1', timeout_s=0.1, sleep=lambda s: None)"):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_f12_oracle.py', 'test_marker_found_with_valid_crc',
     "wo.wait_for_marker(cur, marker=b'MARKER_123456', cmd_id='c1', timeout_s=0.1, sleep=lambda s: None)"):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_f12_oracle.py', 'test_rotation_between_cursor_and_marker',
     "wo.wait_for_marker(cur, marker=b'MARKER_42', cmd_id='c42', timeout_s=0.1, sleep=lambda s: None)"):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_f12_oracle.py', 'test_unreadable_is_environment_fail',
     "wo.wait_for_marker(wo.WalCursor('/nonexistent/raw.wal.ndjson', (0, 0), 0, None), marker=b'M', cmd_id=None, timeout_s=0.0, sleep=lambda s: None)"):
        (1, '受測函式 wait_for_marker 的輸入：紀錄已先寫好或改用假時鐘，不依賴機器速度'),
    ('test_stage0_fakes.py', 'test_fake_port_blocks_until_event_set',
     'done.wait(0.1)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_platform_mgmt.py', 'test_wait_old_daemon_gone_endpoint_down_but_process_alive_times_out',
     "wait_old_daemon_gone('unix:///s', 42, timeout_s=1.0, ping=lambda e: False, alive=lambda p: True, sleep=lambda s: t.__setitem__(0, t[0] + s), monotonic=lambda: t[0])"):
        (1, '注入假時鐘（sleep／monotonic 或模組 time），不依賴實時'),
    ('test_stage0_platform_mgmt.py', 'test_wait_old_daemon_gone_requires_both_conditions',
     "wait_old_daemon_gone('unix:///s', 42, timeout_s=1.0, ping=lambda e: True, alive=lambda p: False, sleep=lambda s: t.__setitem__(0, t[0] + s), monotonic=lambda: t[0])"):
        (1, '注入假時鐘（sleep／monotonic 或模組 time），不依賴實時'),
    ('test_stage0_platform_mgmt.py', 'test_wait_old_daemon_gone_unknown_pid_unprovable_times_out',
     "wait_old_daemon_gone('unix:///s', None, timeout_s=1.0, ping=lambda e: False, alive=lambda p: None, sleep=lambda s: t.__setitem__(0, t[0] + s), monotonic=lambda: t[0])"):
        (1, '注入假時鐘（sleep／monotonic 或模組 time），不依賴實時'),
    ('test_stage0_platform_mgmt.py', 'test_wait_old_daemon_gone_uses_injected_module_clock',
     "setup_cmd.wait_old_daemon_gone('/tmp/old.sock', 42, timeout_s=0.4, ping=lambda _endpoint: False, alive=lambda _pid: True)"):
        (1, '注入假時鐘（sleep／monotonic 或模組 time），不依賴實時'),
    ('test_stage0_session_drain.py', 'test_duplicate_release_waits_for_persist_completion',
     'second_done.wait(0.05)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_session_drain.py', 'test_release_waits_for_inflight_attach_handle_receipt',
     'release_done.wait(0.05)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_session_drain.py', 'test_shutdown_waits_inflight_attach_before_wal_close',
     'stop_finished.wait(0.05)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_tx_permit.py', 'test_interactive_open_command_expired_before_submit_zero_tx',
     'time.monotonic() + 1.0'):
        (1, '傳給產品的時間值（quiet window 結束時刻／假 now），非測試等待'),
    ('test_stage0_tx_permit.py', 'test_invalidation_during_submit_waits_and_counts_committed',
     'arm.join(0.2)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_tx_permit.py', 'test_login_probe_quiet_armed_during_submit_counts_committed',
     'rx.join(0.2)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_tx_permit.py', 'test_self_test_probe_quiet_armed_during_submit_counts_committed',
     'rx.join(0.2)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
    ('test_stage0_uart_exclusive.py', 'TestAttachProbeDrain.test_release_or_bind_waits_until_inflight_probe_stops_before_closing_port',
     'action_done.wait(0.1)'):
        (1, 'W4：已先等到進入阻塞點的事件，短觀察窗只用來確認仍未完成'),
}

#: ``contract_blackbox`` 內的既有筆數。整棵樹在 Stage 3 凍結清單內，本項不修改；
#: 新增任何一筆短等待都會讓筆數對不上。
FROZEN_COUNTS: dict[str, int] = {
    'contract_blackbox/bb_daemon.py': 4,
    'contract_blackbox/bb_faketarget.py': 3,
    'contract_blackbox/bb_l15.py': 5,
    'contract_blackbox/bb_stubd.py': 1,
    'contract_blackbox/extholder.py': 2,
    'contract_blackbox/shelltarget.py': 2,
    'contract_blackbox/slice21/harness.py': 1,
    'contract_blackbox/slice21/test_safety_core.py': 1,
    'contract_blackbox/test_bb_exit_codes_argv.py': 1,
    'contract_blackbox/test_bb_faketarget_p7_selftest.py': 1,
    'contract_blackbox/test_bb_faketarget_s22.py': 7,
    'contract_blackbox/test_bb_harness_selftest.py': 2,
    'contract_blackbox/test_bb_l15_wire_payloads.py': 3,
    'contract_blackbox/test_cli_mgmt_setup.py': 2,
    'contract_blackbox/test_cli_mgmt_supervision_switch.py': 1,
    'contract_blackbox/test_cli_mgmt_update.py': 22,
    'contract_blackbox/test_p7_quiet_reconfirm.py': 1,
    'contract_blackbox/test_s24_file_transfer.py': 1,
    'contract_blackbox/test_s24_flash_endpoint.py': 4,
    'contract_blackbox/test_s24_update_rollback.py': 1,
}


def find_violations(
    sites: list[Site],
    allowed: dict[tuple[str, str, str], tuple[int, str]],
    frozen_counts: dict[str, int],
) -> list[str]:
    """回傳未登記、次數不符、過期或沒寫理由的項目。"""
    problems: list[str] = []
    found = collections.defaultdict(list)
    frozen = collections.defaultdict(list)
    for site in sites:
        if site.path.startswith(FROZEN_PREFIX):
            frozen[site.path].append(site)
        else:
            found[(site.path, site.scope, site.code)].append(site.line)
    for key, lines in sorted(found.items()):
        count, _reason = allowed.get(key, (0, ""))
        if len(lines) != count:
            problems.append(f"{key[0]}:{lines[0]} {key[1]} `{key[2]}` 出現 {len(lines)} 次，登記 {count} 次")
    for key, (count, reason) in sorted(allowed.items()):
        if key not in found:
            problems.append(f"{key[0]} {key[1]} `{key[2]}` 已不存在，請移除登記（原 {count} 次）")
        if not reason.strip():
            problems.append(f"{key[0]} {key[1]} `{key[2]}` 沒有寫理由")
    for path in sorted(set(frozen) | set(frozen_counts)):
        rows, count = frozen.get(path, []), frozen_counts.get(path, 0)
        if len(rows) != count:
            detail = "；".join(f"第 {row.line} 行 `{row.code}`" for row in rows)
            problems.append(f"{path} 有 {len(rows)} 筆短等待，登記 {count} 筆：{detail}")
    return problems


def test_tests_tree_has_no_unlisted_short_waits() -> None:
    problems = find_violations(scan_tree(), ALLOWED, FROZEN_COUNTS)
    assert not problems, (
        "發現未登記的短等待上限。改用 wait_limits 的 EVENT_WAIT_S／GATE_HOLD_S／join_or_fail／wait_until；"
        "上限本身就是判準時，登記到 ALLOWED 並寫明理由：\n" + "\n".join(problems)
    )


@pytest.mark.parametrize("source", [
    "assert ev.wait(1.0)",
    "assert ev.wait(timeout=1)",
    "assert not ev.wait(0.05)",
    "self.assertTrue(ev.wait(2.0), 'x')",
    "ok = ev.wait(1.0)\nassert ok",
    "if not ev.wait(2.0):\n    raise TimeoutError",
    "def f():\n    if not gate.wait(2.0):\n        return None",
    "T = 1.0\nassert ev.wait(T)",
    "BASE = 1.0\nassert ev.wait(BASE * 2)",
    "def f(timeout=2.0):\n    assert ev.wait(timeout)",
    "def f():\n    limit = 1.0\n    thread.join(limit)",
    "class C:\n    LIMIT = 1.0\n    def f(self):\n        assert self.ev.wait(self.LIMIT)",
    "thread.join(1)",
    "lock.acquire(timeout=0.5)",
    "lock.acquire(True, 0.5)",
    "value = queue.get(timeout=1.0)",
    "value = queue.get(True, 1.0)",
    "future.result(1.0)",
    "cond.wait_for(ready, 2.0)",
    "futures.wait(pending, 1.0)",
    "proc.communicate(timeout=2)",
    "wait_until(ready, timeout=2.0)",
    "helpers._join(thread, timeout_s=1.0)",
    "def _wait_until(pred, timeout):\n    pass\n_wait_until(ready, 2.0)",
    "deadline = time.monotonic() + 2.0",
    "def f(timeout=1.0):\n    deadline = monotonic() + timeout",
    "for _ in range(100):\n    if ready():\n        break\n    time.sleep(0.02)",
    "def f():\n    while True:\n        if not ev.wait(1.0):\n            break",
    "bridge.finish_drain(1.0)",
    "bridge.finish_drain(2.0, preserve=True)",
    "receipt = bridge.finish_drain(timeout_s=0.5)",
    "mgr.join_reprobe_workers(2.0)",
    "dispatcher.flush_for_test(timeout=1.0)",
    "def _recv_until(sock, needle, timeout_s):\n    pass\n_recv_until(s, b'x', 2.0)",
    "def _read_until(port, deadline_s):\n    pass\n_read_until(port, 1.0)",
    "from wait_limits import join_or_fail\njoin_or_fail(t, 1.0)",
    "from wait_limits import wait_until\nwait_until(ready, 2.0)",
    "import wait_limits\nwait_limits.join_or_fail(t, 1.0)",
    "def f():\n    t0 = time.monotonic()\n    while time.monotonic() - t0 < 2.0:\n        pass",
    "def f():\n    t0 = time.monotonic()\n    end = t0 + 2.0",
    "for _ in range(20):\n    if ev.wait(0.1):\n        break",
    "for attempt in items:\n    if ev.wait(1.0):\n        break",
    "def f():\n    limit = 1.0\n    def helper():\n        limit = 30.0\n    assert ev.wait(limit)",
    "def f():\n    first, second = 30.0, 1.0\n    ev.wait(second)",
    "def f():\n    first = second = 1.0\n    thread.join(second)",
    "def f():\n    limit = 1.0\n    ev.wait(limit)\n    limit = 30.0",
    "def f(timeout=1.0):\n    ev.wait(timeout)\n    timeout = 30.0",
    "T = 1.0\nclass C:\n    T = 30.0\n    def f(self):\n        assert ev.wait(T)",
    "class C:\n    def setUp(self):\n        self.limit = 1.0\n    def f(self):\n        assert self.ev.wait(self.limit)",
    "class C:\n    LIMIT = 1.0\n    def f(self, timeout=LIMIT):\n        assert self.ev.wait(timeout)",
    "def f(timeout=-1):\n    if fast:\n        timeout = 1.0\n    lock.acquire(timeout=timeout)",
    "assert bridge.wait_for_regex(pat, 0.5)",
    "assert bridge.wait_for_regex(pat, timeout_s=0.5)",
    "assert bridge.wait_for_regex_from(pat, pre, 0.5)",
    "assert bridge.wait_for_regex_from(pat, pre, timeout_s=0.5)",
    "class C:\n    LIMIT = 1.0\n    def setUp(self):\n        self.limit = self.LIMIT\n    def f(self):\n        ev.wait(self.limit)",
    "class C:\n    LIMIT = 1.0\n    def setUp(self):\n        self.limit = C.LIMIT\n    def f(self):\n        ev.wait(self.limit)",
    "T = 1.0\nclass C:\n    T = 30.0\n    def setUp(self):\n        self.limit = T\n    def f(self):\n        ev.wait(self.limit)",
    "class C:\n    def setUp(self):\n        self.a = 1.0\n        self.b = self.a\n    def f(self):\n        ev.wait(self.b)",
    "from tests import wait_limits\nwait_limits.join_or_fail(t, 1.0)",
    "from tests import wait_limits as wl\nwl.wait_until(ready, 2.0)",
    "subprocess.run(cmd, timeout=2.0)",
    "out = subprocess.check_output(cmd, timeout=1)",
    "subprocess.call(cmd, timeout=0.5)",
    "subprocess.check_call(cmd, timeout=2)",
    "for _ in range(0, 100):\n    if ready():\n        break\n    time.sleep(0.02)",
], ids=[
    "wait", "wait_timeout_kw", "wait_not", "assert_true", "wait_result_var", "wait_if_raise",
    "wait_if_return", "const_name", "const_expr", "default_arg", "local_var", "class_attr", "join",
    "acquire_kw", "acquire_pos", "queue_get_kw", "queue_get_pos", "future_result", "cond_wait_for",
    "futures_wait", "communicate", "wait_until_kw", "join_helper_kw", "local_wait_helper",
    "clock_deadline", "clock_deadline_default", "poll_for_sleep", "while_if_wait", "finish_drain",
    "finish_drain_kwargs", "finish_drain_kw", "join_reprobe", "flush_for_test", "recv_until",
    "read_until", "shared_join_or_fail", "shared_wait_until", "module_join_or_fail", "clock_while",
    "clock_name_deadline", "poll_for_wait", "for_items_wait", "nested_local_shadow", "tuple_unpack",
    "chain_assign", "reassigned_after_use", "default_then_reassigned", "class_attr_not_bare",
    "instance_attr", "class_const_default", "acquire_sentinel_then_short",
    "wait_for_regex_pos", "wait_for_regex_kw", "wait_for_regex_from_pos", "wait_for_regex_from_kw",
    "instance_from_class_attr", "instance_from_class_name", "instance_module_shadowed_by_class",
    "instance_chain", "from_package_module", "from_package_module_alias", "subprocess_run",
    "subprocess_check_output", "subprocess_call", "subprocess_check_call", "poll_range_two_args",
])
def test_scanner_catches_common_rewrites(source: str) -> None:
    assert scan_source(source, "sample.py")


@pytest.mark.parametrize("source", [
    "from wait_limits import EVENT_WAIT_S\nassert ev.wait(EVENT_WAIT_S)",
    "import wait_limits\nthread.join(wait_limits.EVENT_WAIT_S)",
    "from wait_limits import join_or_fail\njoin_or_fail(thread)",
    "assert ev.wait(10.0)",
    "ev.wait()",
    "value = config.get('timeout_s', 2.0)",
    "text = ', '.join(['a', 'b'])",
    "path = os.path.join(root, 'x')",
    "while not stop.wait(0.05):\n    pump()",
    "while True:\n    if stop.wait(0.05):\n        return",
    "deadline = time.monotonic() + 30.0",
    "for _ in range(3):\n    send()\n    time.sleep(0.1)",
    "for _ in range(2):\n    for item in items:\n        if item:\n            break\n        time.sleep(0.1)",
    "bridge.finish_drain()",
    "bridge.read_until_prompt(pattern, 1.0)",
    "def f():\n    t0 = time.monotonic()\n    assert time.monotonic() - t0 < 2.0",
    "for _ in range(100):\n    if ev.wait(0.1):\n        break",
    "def f():\n    limit = 30.0\n    def helper():\n        limit = 1.0\n    ev.wait(limit)",
    "LIMIT = 1.0\ndef f():\n    LIMIT = compute()\n    ev.wait(LIMIT)",
    "lock.acquire(timeout=-1)",
    "def f(blocking=True, timeout=-1):\n    inner.acquire(blocking, timeout)",
    "assert bridge.wait_for_regex(pat, 30.0)",
    "assert bridge.wait_for_regex_from(pat, pre, 30.0)",
    "assert bridge.wait_for_regex(pat)",
    "class C:\n    T = 1.0\n    def setUp(self):\n        self.limit = T\n    def f(self):\n        ev.wait(self.limit)",
    "class C:\n    def setUp(self):\n        self.a = 30.0\n        self.b = self.a\n    def f(self):\n        ev.wait(self.b)",
    "from tests import wait_limits\nthread.join(wait_limits.EVENT_WAIT_S)",
    "from tests import wait_limits\nwait_limits.join_or_fail(thread)",
    "subprocess.run(cmd, timeout=30.0)",
    "subprocess.run(cmd, check=True)",
    "runner.run(cmd, timeout=0.5)",
    "for _ in range(0, 100):\n    if ev.wait(0.1):\n        break",
    "for _ in range(0, 3):\n    send()\n    time.sleep(0.1)",
], ids=[
    "shared_const", "shared_module_const", "shared_helper", "long_literal", "no_timeout",
    "dict_get", "str_join", "path_join", "stop_wait_loop", "stop_wait_while_return",
    "long_deadline", "retry_sleep_small", "nested_break", "finish_drain_default",
    "unrelated_read_until", "elapsed_assert", "poll_long_budget", "nested_helper_unused",
    "local_shadows_module", "acquire_unbounded_kw", "acquire_unbounded_delegate",
    "wait_for_regex_long", "wait_for_regex_from_long", "wait_for_regex_default",
    "class_name_not_visible_in_method", "instance_chain_long", "from_package_shared_const",
    "from_package_shared_helper", "subprocess_long", "subprocess_no_timeout", "unrelated_run",
    "poll_range_two_args_long", "retry_range_two_args_small",
])
def test_scanner_ignores_safe_forms(source: str) -> None:
    assert scan_source(source, "sample.py") == []


def test_violation_report_covers_unlisted_stale_and_unreasoned() -> None:
    sites = scan_source("assert ev.wait(1.0)", "sample.py")
    key = ("sample.py", "<module>", "ev.wait(1.0)")
    assert find_violations(sites, {}, {})
    assert find_violations(sites, {key: (1, "")}, {})
    assert find_violations([], {key: (1, "理由")}, {})
    assert find_violations(sites, {key: (1, "理由")}, {}) == []
    frozen = scan_source("assert ev.wait(1.0)", "contract_blackbox/sample.py")
    assert find_violations(frozen, {}, {})
    assert find_violations(frozen, {}, {"contract_blackbox/sample.py": 1}) == []
