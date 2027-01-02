# tests/test_stage3_blackbox_frozen_deps.py
"""P9-T5B 子 PR 5B-2 第 2～3 輪：contract-blackbox 執行期依賴的凍結宣告（U5；審查 STAGE3-81fd77b-2）。

U5 (a)：adapter 在有 contract-blackbox 案時，要求 ``m.tools`` 以 FrozenTree／FrozenFile 宣告實際被執行的測試碼，
缺少就在任何 pytest 啟動前 fail closed；內容是否偏離 ``tool_revision`` 由 T3 ``verify_frozen`` 逐項重驗。
T3 只重驗「已宣告」的項目，所以 adapter 的必要集合必須涵蓋 pytest session 實際載入的全部 repo 內測試碼，
否則某個依賴（例：``tests/ab_env.py`` 決定 A/B artifact 選擇）換版時兩側摘要完全不變、T3 也攔不到。

編排者裁定（第 3 輪）：選定案在 pytest session 內 import、依路徑載入或以子行程執行的 repo 內測試工具碼都必須凍結，
包括 fixture 以子行程執行的 shell 腳本（``scripts/rust/mkbundle.sh``）及其遞移呼叫的 repo 內工具，不採豁免。

本檔五組測試：

1. 靜態閉包：從根 ``tests/conftest.py`` 與 ``tests/contract_blackbox/**`` 出發，凡 repo 內被載入的模組
   （含以 ``spec_from_file_location`` 依路徑載入者）、以子行程執行的腳本（副檔名或 shebang 判定），以及 shell
   腳本以 ``$VAR/…``、``$(…)/…``、``source``／``.`` 引用的 repo 內腳本，都必須落在 adapter 的必要集合內；
   另以替身 repo 證明掃描器確實抓得到新增的子行程腳本；
2. 必要集合中任一項未宣告 → 整側 INFRA，且 pytest 呼叫次數為 0；
3. 只以 adapter 必要集合（加上 T3 loader 自行要求的 ``tools/stage3``）宣告 ``m.tools`` 時，任一執行期依賴
   的內容偏離，T3 ``verify_frozen`` 都會回報 mismatch（即 A/B 動作之前就拒絕）；
4. 審查反例回歸：固定原 revision、只宣告修正前的必要集合，把子行程腳本改成失敗結束，T3 仍回 ``[]``；
   adapter 必須在 pytest 啟動前拒絕並回報精確的缺漏清單；
5. 只雜湊、不載入也不執行的函式範圍（靜態閉包不沿其路徑常數前進）不得含任何子行程或載入呼叫。

產品碼（``sw_core/``、``serialwrap``、``serialwrap.py``、``serialwrapd.py``）雖會被根 conftest、live guard 或
建置腳本載入，但屬產品而非測試碼，由 A/B manifest 的 artifact 身分處理（編排者裁定），本檔排除並明列。

本檔為 core_portable、memory_only：只讀原始碼 AST、腳本文字與替身 repo，不啟動任何 daemon、腳本或真的 pytest
子行程；腳本辨識只用副檔名與 shebang 首行，不依賴 exec bit（原生 Windows 亦可執行）。
"""
from __future__ import annotations

import ast
import dataclasses
import importlib
import json
import re
import shutil
from collections.abc import Iterable, Mapping
from pathlib import Path
from typing import Any

import pytest

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_suites as fs
import fakes_suites_blackbox as fb
import stage3_fakes as fakes
import test_stage3_ab_manifest as t3
from tools.stage3 import ab_manifest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
NOW = "2026-12-12T00:00:00+00:00"
BB = fb.PLAIN_BB
BLACKBOX_TREE = "tests/contract_blackbox"

# pytest session 執行期的 import 搜尋根（依載入鏈實際插入 sys.path 的位置）：
# rootdir prepend 模式插入 tests/、tests/contract_blackbox/；slice21／slice22 conftest 插入 slice21/；
# resource_report_plugin 插入 repo 根；bb_l15 插入 tools/uart_stdio_bridge/src。
_IMPORT_ROOTS = (
    "tests",
    "tests/contract_blackbox",
    "tests/contract_blackbox/slice21",
    ".",
    "tools/uart_stdio_bridge/src",
)
# 每案 pytest session 一定載入的 conftest（依 nodeid 所在目錄鏈）。
_CONFTESTS = (
    "tests/conftest.py",
    "tests/contract_blackbox/conftest.py",
    "tests/contract_blackbox/slice21/conftest.py",
    "tests/contract_blackbox/slice22/conftest.py",
)
# 產品碼：不屬測試碼凍結範圍，由 A/B manifest 的 artifact 身分處理（編排者裁定）。
# 根目錄的 ``serialwrap`` 是無副檔名的 CLI 入口（shebang Python 腳本），同屬產品。
_PRODUCT = ("sw_core/", "serialwrap", "serialwrap.py", "serialwrapd.py")
# 以子行程執行的非 Python 腳本副檔名；無副檔名者以 shebang 首行判定。
_SCRIPT_SUFFIXES = (".sh", ".bash", ".ps1")
# 只計算雜湊、不載入也不執行所列路徑的函式範圍（引用檔 → 函式名）：範圍內的路徑常數不是閉包的邊。
# 範圍內不得出現任何子行程或載入呼叫，且必須仍引用 repo 內檔案（``test_hash_only_scopes_*`` 核對，過期即紅）。
_HASH_ONLY_SCOPES: Mapping[str, tuple[str, ...]] = {
    # 只回報建置器、隔離入口與正式更新測試的 SHA-256（prepare_v051_ci_thin_bundles.py:40-49）；
    # 其中 blackbox_sandbox.sh、test_cli_mgmt_update.py、test_v051_ci_thin_bundle_pairing.py 不被執行或載入。
    "tests/contract_blackbox/prepare_v051_ci_thin_bundles.py": ("_source_fingerprints",),
}
# 位於 tests/contract_blackbox 之外、選定 57 案在 pytest session 內 import、依路徑載入或以子行程執行的
# repo 內測試工具碼（第 2 輪審查點名三檔與補查；第 3 輪補子行程執行的建置腳本閉包）。
RUNTIME_DEPENDENCIES = (
    "tests/conftest.py",
    "tests/ab_env.py",
    "tests/liveguard.py",
    "tests/resource_report_plugin.py",
    "tests/resource_report.py",
    "tests/windows_home_snapshot.py",
    "realhw/deployed_content.py",
    "scripts/rust/event_latency_measure.py",
    "scripts/rust/p7_ab_report.py",
    "scripts/rust/probe_daemon_version.py",
    # s24-upd-rollback-cross-stage（test_s24_update_rollback.py:171）與 s24-upd-guards（update_bundles →
    # bb_l15.py:112 → prepare_v051_ci_thin_bundles.py:177／:283）以子行程執行。
    "scripts/rust/mkbundle.sh",
    # mkbundle.sh 以 ``python3 "$REPO_ROOT/…"`` 呼叫：--release-bundle（測試鉤子檢查、v053 S3 符號目錄）與
    # --with-com0com 分支。靜態閉包不評估執行期旗標，分支內呼叫的 repo 內工具一律納入。
    "scripts/rust/check_test_hook_markers.py",
    "scripts/rust/extract_com0com.py",
    "scripts/rust/com0com_digest.py",
    "scripts/rust/release_symbols.py",
    "scripts/rust/bundle_python_runtime.py",
    "scripts/rust/third_party_licenses.py",
    "scripts/rust/check_regex_engine.py",
    "scripts/rust/check_link_profile.py",
    "tools/uart_stdio_bridge",
    "tools/stage3",
)


def _adapter() -> Any:
    return importlib.import_module("tools.stage3.suites.contract_blackbox")


def _required() -> tuple[tuple[str, ...], tuple[str, ...]]:
    adapter = _adapter()
    return tuple(adapter.FROZEN_TEST_TREES), tuple(adapter.FROZEN_TEST_FILES)


def _covered(rel: str, trees: tuple[str, ...], files: tuple[str, ...]) -> bool:
    return rel in files or any(rel == tree or rel.startswith(tree + "/") for tree in trees)


def _is_product(rel: str) -> bool:
    return any(rel == prefix or (prefix.endswith("/") and rel.startswith(prefix)) for prefix in _PRODUCT)


# ---------------------------------------------------------------- 1. 靜態 import／路徑載入／子行程閉包


def _resolve_module(module: str, root: Path = REPO_ROOT) -> str | None:
    parts = module.split(".")
    for import_root in _IMPORT_ROOTS:
        base = (root / import_root).joinpath(*parts)
        for candidate in (base.with_suffix(".py"), base / "__init__.py"):
            if candidate.is_file():
                return candidate.resolve().relative_to(root.resolve()).as_posix()
    return None


def _string_chain(node: ast.AST) -> list[str]:
    """``a / "x" / "y"`` 路徑鏈中的字串常數（非字串的節點不貢獻）。"""
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        return _string_chain(node.left) + _string_chain(node.right)
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return [node.value]
    return []


def _scope_nodes(tree: ast.AST, names: Iterable[str]) -> set[int]:
    """指定名稱的函式範圍內全部節點（以 ``id`` 記）。"""
    wanted = set(names)
    nodes: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in wanted:
            nodes.update(id(child) for child in ast.walk(node))
    return nodes


# 以多個參數組路徑的呼叫：``os.path.join(a, "x", "y")``、``base.joinpath("x", "y")``、``Path(a, "x", "y")``。
_JOIN_CALLS = frozenset({"join", "joinpath", "Path", "PurePath", "PurePosixPath", "PureWindowsPath"})


def _join_chain(node: ast.Call) -> list[str]:
    func = node.func
    name = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", None)
    if name not in _JOIN_CALLS:
        return []
    chain = _string_chain(func.value) if name == "joinpath" and isinstance(func, ast.Attribute) else []
    for arg in node.args:
        chain += _string_chain(arg)
    return chain


def _path_literals(tree: ast.AST, skip: set[int] = frozenset()) -> set[str]:
    """以路徑鏈、多參數 join 或含 ``/`` 的字串常數表示的候選相對路徑（不限副檔名；是否為腳本由解析後的檔案判定）。"""
    found: set[str] = set()
    for node in ast.walk(tree):
        if id(node) in skip:
            continue
        chain: list[str] = []
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            chain = _string_chain(node)
        elif isinstance(node, ast.Call):
            chain = _join_chain(node)
        elif isinstance(node, ast.Constant) and isinstance(node.value, str) and "/" in node.value:
            chain = [node.value]
        candidate = "/".join(part.strip("/") for part in chain if part.strip("/"))
        if candidate and not candidate.startswith("/") and "\n" not in candidate and len(candidate) <= 255:
            found.add(candidate)
    return found


def _resolve_path(candidate: str, owner: Path, root: Path = REPO_ROOT) -> str | None:
    root = root.resolve()
    for base in (root, owner.parent, *owner.parents):
        path = base / candidate
        try:
            if path.is_file():
                resolved = path.resolve()
                if root in resolved.parents:
                    return resolved.relative_to(root).as_posix()
        except (OSError, ValueError):
            continue
        if base == root.parent:
            break
    return None


def _script_kind(path: Path) -> str | None:
    """``python``／``shell``（以子行程執行或依路徑載入的腳本）；資料檔回 None。"""
    if path.suffix == ".py":
        return "python"
    if path.suffix in _SCRIPT_SUFFIXES:
        return "shell"
    try:
        with path.open("rb") as handle:
            first = handle.readline(256)
    except OSError:
        return None
    if not first.startswith(b"#!"):
        return None
    return "python" if b"python" in first else "shell"


# shell 腳本對 repo 路徑的引用：``$VAR/…``、``${VAR}/…``、``$(…)/…``（引號內外皆可），以及 ``source``／``.``。
_SHELL_VAR_PATH = re.compile(
    r"(?:\$\{?[A-Za-z_][A-Za-z0-9_]*\}?|\$\((?:[^()]|\([^()]*\))*\))/([A-Za-z0-9_.+@-][A-Za-z0-9_.+@/-]*)"
)
_SHELL_SOURCE = re.compile(r"(?m)^\s*(?:source|\.)\s+[\"']?([A-Za-z0-9_.+@-][A-Za-z0-9_.+@/-]*)")
# 裸相對路徑的執行：直譯器（可帶旗標）之後，或命令位置（行首、``;``／``&``／``|`` 之後、``$(`` 之內）。
_SHELL_REL_TOKEN = r"[\"']?(\.{0,2}/?[A-Za-z0-9_.+@-]+(?:/[A-Za-z0-9_.+@-]+)+)"
_SHELL_INTERPRETER = re.compile(
    r"(?<![\w./-])(?:python3?(?:\.\d+)?|bash|sh|exec|env)\s+(?:-{1,2}[A-Za-z][\w-]*\s+)*" + _SHELL_REL_TOKEN
)
_SHELL_COMMAND = re.compile(r"(?m)(?:^|[;&|]|\$\()\s*" + _SHELL_REL_TOKEN)
# shell 內嵌 Python（``python3 - <<PY``、``-c '…'``）的 import。
_SHELL_PY_IMPORT = re.compile(r"\b(?:from\s+([A-Za-z_][\w.]*)\s+import\b|import\s+([A-Za-z_][\w.]*))")


def _python_edges(owner: Path, rel: str, root: Path, hash_only: Mapping[str, tuple[str, ...]]) -> set[str]:
    tree = ast.parse(owner.read_text(encoding="utf-8"), filename=rel)
    edges: set[str] = set()
    for node in ast.walk(tree):
        modules: list[str] = []
        if isinstance(node, ast.Import):
            modules = [alias.name for alias in node.names]
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            modules = [node.module, *(f"{node.module}.{alias.name}" for alias in node.names)]
        for module in modules:
            target = _resolve_module(module, root)
            if target is not None:
                edges.add(target)
    skip = _scope_nodes(tree, hash_only.get(rel, ()))
    for candidate in _path_literals(tree, skip):
        target = _resolve_path(candidate, owner, root)
        if target is not None and _script_kind(root / target) is not None:
            edges.add(target)
    return edges


def _shell_edges(owner: Path, root: Path) -> set[str]:
    text = owner.read_text(encoding="utf-8", errors="replace")
    edges: set[str] = set()
    candidates = {
        *_SHELL_VAR_PATH.findall(text),
        *_SHELL_SOURCE.findall(text),
        *_SHELL_INTERPRETER.findall(text),
        *_SHELL_COMMAND.findall(text),
    }
    for candidate in candidates:
        target = _resolve_path(candidate.rstrip("/"), owner, root)
        if target is not None and _script_kind(root / target) is not None:
            edges.add(target)
    for match in _SHELL_PY_IMPORT.finditer(text):
        target = _resolve_module(match.group(1) or match.group(2), root)
        if target is not None:
            edges.add(target)
    return edges


def _runtime_start(root: Path = REPO_ROOT) -> list[str]:
    selected = {fb.source_ref_of(case_id).split("::", 1)[0] for case_id in fb.blackbox_case_ids()}
    helpers = set()
    for path in (root / BLACKBOX_TREE).rglob("*"):
        if "__pycache__" in path.parts or not path.is_file() or path.name.startswith("test_"):
            continue
        # 非測試模組的 helper，以及樹內可被執行的腳本（stubs/bin、bin 等無副檔名 shebang 檔）。
        if _script_kind(path) is not None:
            helpers.add(path.relative_to(root).as_posix())
    return sorted({*_CONFTESTS, *selected, *helpers})


def _runtime_closure(
    root: Path = REPO_ROOT,
    start: Iterable[str] | None = None,
    hash_only: Mapping[str, tuple[str, ...]] = _HASH_ONLY_SCOPES,
) -> set[str]:
    """選定 57 案的 pytest session 載入或執行的 repo 內檔案（Python 與腳本；不遞迴進產品碼）。"""
    root = root.resolve()
    seen: set[str] = set()
    todo = list(_runtime_start(root) if start is None else start)
    while todo:
        rel = todo.pop()
        if rel in seen:
            continue
        seen.add(rel)
        if _is_product(rel):
            continue
        owner = root / rel
        kind = _script_kind(owner)
        if kind == "python":
            edges = _python_edges(owner, rel, root, hash_only)
        elif kind == "shell":
            edges = _shell_edges(owner, root)
        else:
            continue
        todo.extend(target for target in edges if target not in seen)
    return seen


def _uncovered(closure: Iterable[str], trees: tuple[str, ...], files: tuple[str, ...]) -> list[str]:
    """閉包中位於黑箱樹外、非產品碼、且未被給定凍結集合涵蓋的項目。"""
    return sorted(
        rel for rel in closure
        if not rel.startswith(BLACKBOX_TREE + "/") and not _is_product(rel) and not _covered(rel, trees, files)
    )


def test_blackbox_frozen_set_covers_runtime_import_closure():
    closure = _runtime_closure()
    outside = {rel for rel in closure if not rel.startswith(BLACKBOX_TREE + "/") and not _is_product(rel)}
    for rel in RUNTIME_DEPENDENCIES:
        assert (REPO_ROOT / rel).exists(), rel
        if (REPO_ROOT / rel).is_file():
            assert rel in outside, f"{rel} 已不在執行期閉包內，RUNTIME_DEPENDENCIES 過期"
    listed_trees = tuple(rel for rel in RUNTIME_DEPENDENCIES if (REPO_ROOT / rel).is_dir())
    unlisted = sorted(rel for rel in outside if not _covered(rel, listed_trees, RUNTIME_DEPENDENCIES))
    assert not unlisted, f"執行期閉包出現 RUNTIME_DEPENDENCIES 未列的依賴：{unlisted}"
    trees, files = _required()
    uncovered = _uncovered(closure, trees, files)
    assert not uncovered, f"contract-blackbox 執行期載入或執行、但 adapter 未要求凍結的 repo 測試碼：{uncovered}"


def test_blackbox_runtime_closure_includes_subprocess_bundle_script_chain():
    """審查 STAGE3-81fd77b-2：fixture 以子行程執行的 mkbundle.sh 及其呼叫的 repo 內工具都在閉包內。"""
    closure = _runtime_closure()
    for rel in (
        "scripts/rust/mkbundle.sh",
        "scripts/rust/check_test_hook_markers.py",
        "scripts/rust/extract_com0com.py",
        "scripts/rust/com0com_digest.py",
        "scripts/rust/release_symbols.py",
        "scripts/rust/bundle_python_runtime.py",
        "scripts/rust/third_party_licenses.py",
        "scripts/rust/check_regex_engine.py",
        "scripts/rust/check_link_profile.py",
    ):
        assert rel in closure, f"{rel} 應由選定案的 fixture 以子行程（遞移）執行"
    # 只被雜湊的路徑不算執行：blackbox_sandbox.sh 只出現在 _source_fingerprints；run-systemd.sh 只由
    # 非選定的 test_cli_mgmt_update 測試函式執行，該模組只因 _source_fingerprints 的雜湊清單被引用。
    for rel in ("scripts/rust/blackbox_sandbox.sh", "scripts/docker/run-systemd.sh",
                "tests/contract_blackbox/test_cli_mgmt_update.py"):
        assert rel not in closure, f"{rel} 不應進入選定案的執行期閉包"


def _write(root: Path, rel: str, text: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def test_closure_scanner_detects_new_unfrozen_subprocess_scripts(tmp_path):
    """掃描器自我驗證：新增一個未凍結的子行程腳本（含 shell 遞移呼叫），閉包核對必須回報。"""
    root = tmp_path / "repo"
    start = "tests/contract_blackbox/conftest.py"
    _write(root, start, (
        "import subprocess\n"
        "from pathlib import Path\n"
        "ROOT = Path(__file__).resolve().parents[2]\n"
        "def fixture():\n"
        "    subprocess.run(['bash', str(ROOT / 'scripts' / 'rust' / 'new_tool.sh')], check=True)\n"
        "    subprocess.run(['bash', 'scripts/rust/exec_and_hash.sh'], check=True)\n"
        "def _source_fingerprints():\n"
        "    return [ROOT / 'scripts' / 'rust' / 'hashed_only.sh', ROOT / 'scripts' / 'rust' / 'exec_and_hash.sh']\n"
    ))
    _write(root, "scripts/rust/new_tool.sh", (
        "#!/usr/bin/env bash\n"
        'REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"\n'
        'source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"\n'
        'python3 "$REPO_ROOT/scripts/rust/helper.py" --flag\n'
        'cat "$REPO_ROOT/contracts/data.json"\n'
    ))
    _write(root, "scripts/rust/lib.sh", ". ./nested.sh\n")
    _write(root, "scripts/rust/nested.sh", "true\n")
    _write(root, "scripts/rust/helper.py", "import sys\nsys.exit(0)\n")
    _write(root, "scripts/rust/hashed_only.sh", "exit 0\n")
    _write(root, "scripts/rust/exec_and_hash.sh", "exit 0\n")
    _write(root, "contracts/data.json", "{}\n")
    hash_only = {start: ("_source_fingerprints",)}

    closure = _runtime_closure(root, [start], hash_only)
    expected = [
        "scripts/rust/exec_and_hash.sh",
        "scripts/rust/helper.py",
        "scripts/rust/lib.sh",
        "scripts/rust/nested.sh",
        "scripts/rust/new_tool.sh",
    ]
    assert _uncovered(closure, (BLACKBOX_TREE,), ()) == expected
    # 只在雜湊範圍內出現的路徑不算執行；資料檔不是腳本。
    assert "scripts/rust/hashed_only.sh" not in closure
    assert "contracts/data.json" not in closure
    # 凍結後即不再回報；漏凍任何一支都會回報該支。
    assert _uncovered(closure, (BLACKBOX_TREE,), tuple(expected)) == []
    assert _uncovered(closure, (BLACKBOX_TREE,), tuple(expected[1:])) == expected[:1]
    # 移除雜湊範圍設定時，只雜湊的路徑會被保守視為執行。
    assert "scripts/rust/hashed_only.sh" in _runtime_closure(root, [start], {})


_CONFTEST_HEAD = (
    "import os, subprocess, sys\n"
    "from pathlib import Path\n"
    "ROOT = Path(__file__).resolve().parents[2]\n"
)
_OUTER_SHELL = (
    "import subprocess\n"
    "from pathlib import Path\n"
    "ROOT = Path(__file__).resolve().parents[2]\n"
    "def fixture():\n"
    "    subprocess.run(['bash', str(ROOT / 'scripts' / 'rust' / 'outer.sh')], check=True)\n"
)


@pytest.mark.parametrize(("start_text", "outer_text", "target"), [
    pytest.param(
        _CONFTEST_HEAD + "def f():\n    subprocess.run(['bash', os.path.join(ROOT, 'scripts', 'rust', 'joined.sh')])\n",
        None, "scripts/rust/joined.sh", id="os-path-join",
    ),
    pytest.param(
        _CONFTEST_HEAD + "def f():\n    subprocess.run(['bash', str(ROOT.joinpath('scripts', 'rust', 'joinpath.sh'))])\n",
        None, "scripts/rust/joinpath.sh", id="joinpath-multi-arg",
    ),
    pytest.param(
        _CONFTEST_HEAD + "def f():\n    subprocess.run([sys.executable, str(Path(ROOT, 'scripts', 'rust', 'multi.py'))])\n",
        None, "scripts/rust/multi.py", id="path-multi-arg",
    ),
    pytest.param(
        _OUTER_SHELL,
        '#!/usr/bin/env bash\ncd "$REPO_ROOT" && python3 -I -B scripts/rust/rel_tool.py --flag\n',
        "scripts/rust/rel_tool.py", id="shell-python-relative",
    ),
    pytest.param(
        _OUTER_SHELL,
        '#!/usr/bin/env bash\ncd "$REPO_ROOT" && scripts/rust/cmd_tool.sh --flag\n',
        "scripts/rust/cmd_tool.sh", id="shell-command-relative",
    ),
])
def test_closure_scanner_detects_alternate_path_spellings(tmp_path, start_text, outer_text, target):
    """多參數 join／joinpath／Path 與 shell 內的裸相對路徑呼叫，同樣要被當成子行程腳本回報。"""
    root = tmp_path / "repo"
    start = "tests/contract_blackbox/conftest.py"
    _write(root, start, start_text)
    if outer_text is not None:
        _write(root, "scripts/rust/outer.sh", outer_text)
    _write(root, target, "exit 0\n" if target.endswith(".sh") else "import sys\nsys.exit(0)\n")
    closure = _runtime_closure(root, [start], {})
    expected = sorted({target, *(("scripts/rust/outer.sh",) if outer_text is not None else ())})
    assert _uncovered(closure, (BLACKBOX_TREE,), ()) == expected


# ---------------------------------------------------------------- 2. 未宣告 → 任何 pytest 前 INFRA


@pytest.fixture(scope="module")
def blackbox_template(tmp_path_factory: pytest.TempPathFactory) -> Path:
    repo = tmp_path_factory.mktemp("bb-frozen-template") / "repo"
    fb.blackbox_manifest(repo, case_ids=[BB])
    return repo


def _run_with_tools(repo: Path, out: Path, keep: Any) -> tuple[Any, fb.BlackboxRunner, Any]:
    m = ab_manifest.load_manifest(repo / "ab-manifest.json", repo_root=repo)
    m = dataclasses.replace(m, tools=tuple(item for item in m.tools if keep(item.path)))
    side = next(side for side in m.sides if side.label == "B")
    inst = fs.make_instance(m, side, round=1, base_dir=out)
    runner, _blackbox, _functest = fb.combined_runner(repo)
    suites = importlib.import_module("tools.stage3.suites")
    _adapter()
    result = suites.run_side(m, side, inst, run=runner, spawn=runner.spawn, now=lambda: NOW,
                             probe=fs.RecordingProbe())
    return result, runner, m


def _run_side(repo: Path, out: Path, *, drop: str) -> tuple[Any, fb.BlackboxRunner]:
    m = ab_manifest.load_manifest(repo / "ab-manifest.json", repo_root=repo)
    assert any(item.path == drop for item in m.tools), f"替身 manifest 未宣告 {drop}"
    result, runner, kept = _run_with_tools(repo, out, lambda path: path != drop)
    assert len(kept.tools) == len(m.tools) - 1, f"替身 manifest 未宣告 {drop}"
    return result, runner


@pytest.mark.parametrize("rel", RUNTIME_DEPENDENCIES + tuple(fb.BLACKBOX_TOOL_TREES))
def test_blackbox_undeclared_runtime_dependency_fails_closed_before_pytest(blackbox_template, tmp_path, rel):
    repo = tmp_path / "repo"
    shutil.copytree(blackbox_template, repo)
    result, runner = _run_side(repo, tmp_path / "out", drop=rel)
    assert result.status == "INFRA_ERROR", result.notes
    assert runner.pytest_calls() == [], "未凍結的測試碼必須在任何 pytest 啟動前拒絕"
    assert any("not frozen" in str(note) and rel in str(note) for note in result.notes), result.notes


# ---------------------------------------------------------------- 3. 內容偏離由 T3 拒絕（只靠 adapter 必要集合）


def _write_stub(repo: Path, rel: str, *, tree: bool) -> None:
    path = repo / rel
    if tree:
        if not path.is_dir():
            path.mkdir(parents=True, exist_ok=True)
            (path / "__init__.py").write_text(f"# {rel} 測試替身\n", encoding="utf-8", newline="\n")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"# {rel} 測試替身\n", encoding="utf-8", newline="\n")


def _drift(repo: Path, rel: str) -> None:
    path = repo / rel
    if path.is_dir():
        path = next(p for p in sorted(path.rglob("*")) if p.is_file() and "__pycache__" not in p.parts)
    path.write_bytes(path.read_bytes() + b"\n# drift\n")


def _t3_manifest(
    root: Path,
    trees: tuple[str, ...],
    files: tuple[str, ...],
    *,
    stubs: tuple[str, ...] = (),
    contents: Mapping[str, str] | None = None,
) -> Any:
    """替身 repo：只以給定的 trees／files 宣告 ``m.tools``（雜湊取自當下內容，即固定的原 revision）。

    ``stubs``／``contents`` 是存在於 repo、但是否宣告由 trees／files 決定的其他檔案。
    """
    # manifest schema 對 L1.5 本身另要求的三棵樹（``ab_manifest.schema.json`` 的 tools ``contains``）。
    trees = tuple(dict.fromkeys(("tools/stage3", "tools/uart_stdio_bridge", "func-test", *trees)))
    path = fakes.write_ab_manifest(root)
    for tree in trees:
        _write_stub(root, tree, tree=True)
    for file in files:
        _write_stub(root, file, tree=False)
    for rel in stubs:
        _write_stub(root, rel, tree=rel.startswith("tools/"))
    for rel, text in (contents or {}).items():
        _write(root, rel, text)
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc["tools"] = [{"path": tree, "tree_sha256": fakes.tree_sha256(root / tree)} for tree in trees]
    doc["tools"] += [{"path": file, "sha256": fakes.sha256_file(root / file)} for file in files]
    path.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    manifest = t3._load(path)
    assert t3._verify(manifest, root) == [], "替身基準本身必須通過 T3"
    return manifest


@pytest.mark.parametrize("rel", RUNTIME_DEPENDENCIES)
def test_blackbox_runtime_dependency_drift_rejected_by_t3_with_required_set_only(tmp_path, rel):
    trees, files = _required()
    manifest = _t3_manifest(tmp_path, trees, files, stubs=(rel,))
    _drift(tmp_path, rel)
    violations = t3._verify(manifest, tmp_path)
    assert any(rel in violation and "mismatch" in violation for violation in violations), (
        f"只以 adapter 必要集合宣告時，{rel} 的內容偏離必須被 T3 拒絕：{violations}"
    )


# ---------------------------------------------------------------- 4. 審查 STAGE3-81fd77b-2 反例回歸

# 修正前（98c11bbf）adapter 的必要集合，以字面固定作為反例基準（不得改由 adapter 讀取，否則成同義反覆）。
_PRE_FIX_TREES = ("tests/contract_blackbox", "tools/stage3", "tools/uart_stdio_bridge")
_PRE_FIX_FILES = (
    "tests/conftest.py",
    "tests/ab_env.py",
    "tests/liveguard.py",
    "tests/resource_report_plugin.py",
    "tests/resource_report.py",
    "tests/windows_home_snapshot.py",
    "realhw/deployed_content.py",
    "scripts/rust/event_latency_measure.py",
    "scripts/rust/p7_ab_report.py",
    "scripts/rust/probe_daemon_version.py",
)
# 本輪補入的子行程執行腳本閉包，依 adapter 必要集合的宣告順序（即缺漏清單的回報順序）。
_SUBPROCESS_SCRIPTS = (
    "scripts/rust/mkbundle.sh",
    "scripts/rust/check_test_hook_markers.py",
    "scripts/rust/extract_com0com.py",
    "scripts/rust/com0com_digest.py",
    "scripts/rust/release_symbols.py",
    "scripts/rust/bundle_python_runtime.py",
    "scripts/rust/third_party_licenses.py",
    "scripts/rust/check_regex_engine.py",
    "scripts/rust/check_link_profile.py",
)


def _script_body(rel: str, code: int) -> str:
    """原 revision（code=0）與偏離後（code=1）的腳本內容：直接以失敗結束。"""
    if rel.endswith(".py"):
        return f"import sys\nsys.exit({code})\n"
    return f"#!/usr/bin/env bash\nexit {code}\n"


def _declared(m: Any) -> set[str]:
    return {item.path for item in m.tools}


# Stage 3 N3：替身 manifest 另以單檔項目凍結規則檔（design-newwork §4.1 第 3 點）；它不是測試碼、不屬 U5 必要集合，
# 但同在 ``m.tools``，所以「宣告集合恰為…」的前提要一併列入。
_RULES_FROZEN = (fb.RULES_REL,)


def test_pre_fix_required_set_only_reports_exact_missing_scripts(blackbox_template, tmp_path):
    """只宣告修正前的必要集合時，adapter 在 pytest 前拒絕，並依序回報全部新增的子行程腳本。"""
    repo = tmp_path / "repo"
    shutil.copytree(blackbox_template, repo)
    for rel in _SUBPROCESS_SCRIPTS:
        _write(repo, rel, _script_body(rel, 1))
    result, runner, m = _run_with_tools(repo, tmp_path / "out", lambda path: path not in _SUBPROCESS_SCRIPTS)
    assert _declared(m) == {*_PRE_FIX_TREES, *_PRE_FIX_FILES, "func-test", *_RULES_FROZEN}, "反例前提：只宣告修正前的必要集合"
    assert _adapter()._missing_frozen_code(m) == list(_SUBPROCESS_SCRIPTS)
    assert result.status == "INFRA_ERROR", result.notes
    assert runner.pytest_calls() == [], "未凍結的子行程腳本必須在任何 pytest 啟動前拒絕"
    assert result.notes == (
        f"contract-blackbox test code is not frozen: {', '.join(_SUBPROCESS_SCRIPTS)} ({BB})",
    )


@pytest.mark.parametrize("script", _SUBPROCESS_SCRIPTS)
def test_subprocess_script_exit1_drift_outside_declared_set_rejected_before_pytest(
    blackbox_template, tmp_path, script
):
    """審查反例：固定原 revision、腳本 exit 0 → exit 1；T3 只重驗已宣告項而回 ``[]``，adapter 必須拒絕。"""
    # 前提（審查者原反例）：只宣告修正前必要集合時，T3 verify_frozen 看不到這支腳本的偏離。
    t3_root = tmp_path / "t3"
    manifest = _t3_manifest(t3_root, _PRE_FIX_TREES, _PRE_FIX_FILES,
                            contents={script: _script_body(script, 0)})
    _write(t3_root, script, _script_body(script, 1))
    assert t3._verify(manifest, t3_root) == [], "反例前提：T3 只重驗已宣告項，未宣告腳本的偏離不會被它攔下"

    # adapter：宣告修正前集合與其餘新增腳本，只漏這一支 → 精確回報這一支，且 pytest 未啟動。
    repo = tmp_path / "repo"
    shutil.copytree(blackbox_template, repo)
    _write(repo, script, _script_body(script, 1))  # 未宣告項：偏離後的內容即執行時內容
    result, runner, m = _run_with_tools(repo, tmp_path / "out", lambda path: path != script)
    others = set(_SUBPROCESS_SCRIPTS) - {script}
    assert _declared(m) == {*_PRE_FIX_TREES, *_PRE_FIX_FILES, "func-test", *_RULES_FROZEN, *others}
    assert _adapter()._missing_frozen_code(m) == [script]
    assert result.status == "INFRA_ERROR", result.notes
    assert runner.pytest_calls() == [], "未凍結的子行程腳本必須在任何 pytest 啟動前拒絕"
    assert result.notes == (f"contract-blackbox test code is not frozen: {script} ({BB})",)


# ---------------------------------------------------------------- 5. 只雜湊範圍不得執行或載入

# 子行程與依路徑載入的呼叫名稱（屬性或裸名）。
_EXEC_OR_LOAD_CALLS = frozenset({
    "run", "Popen", "call", "check_call", "check_output", "system", "popen",
    "execv", "execve", "execvp", "execvpe", "execl", "execle", "execlp", "execlpe",
    "spawnv", "spawnve", "spawnvp", "spawnvpe", "spawnl", "spawnle", "spawnlp", "spawnlpe",
    "create_subprocess_exec", "create_subprocess_shell",
    "run_path", "run_module", "spec_from_file_location", "import_module", "exec_module", "load_module",
    "__import__", "exec", "eval", "compile",
})


@pytest.mark.parametrize(("rel", "scope"), [
    (rel, scope) for rel, scopes in sorted(_HASH_ONLY_SCOPES.items()) for scope in scopes
])
def test_hash_only_scopes_neither_execute_nor_load(rel, scope):
    owner = REPO_ROOT / rel
    tree = ast.parse(owner.read_text(encoding="utf-8"), filename=rel)
    functions = [node for node in ast.walk(tree)
                 if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == scope]
    assert functions, f"{rel} 已無 {scope}，_HASH_ONLY_SCOPES 過期"
    for function in functions:
        calls = []
        for node in ast.walk(function):
            if isinstance(node, ast.Call):
                func = node.func
                name = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", None)
                if name in _EXEC_OR_LOAD_CALLS:
                    calls.append(f"{name}@{node.lineno}")
        assert not calls, f"{rel}::{scope} 含子行程或載入呼叫，不得視為只雜湊範圍：{calls}"
        referenced = {
            target for candidate in _path_literals(function)
            if (target := _resolve_path(candidate, owner)) is not None
        }
        assert referenced, f"{rel}::{scope} 已不引用任何 repo 內檔案，_HASH_ONLY_SCOPES 過期"
