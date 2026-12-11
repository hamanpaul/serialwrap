# tests/test_stage3_blackbox_frozen_deps.py
"""P9-T5B 子 PR 5B-2 第 2 輪：contract-blackbox 執行期依賴的凍結宣告（U5；審查 STAGE3-81fd77b-2）。

U5 (a)：adapter 在有 contract-blackbox 案時，要求 ``m.tools`` 以 FrozenTree／FrozenFile 宣告實際被執行的測試碼，
缺少就在任何 pytest 啟動前 fail closed；內容是否偏離 ``tool_revision`` 由 T3 ``verify_frozen`` 逐項重驗。
T3 只重驗「已宣告」的項目，所以 adapter 的必要集合必須涵蓋 pytest session 實際載入的全部 repo 內測試碼，
否則某個依賴（例：``tests/ab_env.py`` 決定 A/B artifact 選擇）換版時兩側摘要完全不變、T3 也攔不到。

本檔三組測試：

1. 靜態 import 閉包：從根 ``tests/conftest.py`` 與 ``tests/contract_blackbox/**`` 出發，凡 repo 內被載入的模組
   （含以 ``spec_from_file_location`` 依路徑載入者）都必須落在 adapter 的必要集合內；
2. 必要集合中任一項未宣告 → 整側 INFRA，且 pytest 呼叫次數為 0；
3. 只以 adapter 必要集合（加上 T3 loader 自行要求的 ``tools/stage3``）宣告 ``m.tools`` 時，任一執行期依賴
   的內容偏離，T3 ``verify_frozen`` 都會回報 mismatch（即 A/B 動作之前就拒絕）。

``sw_core/``（Python 基線產品碼）雖會被根 conftest 的 autouse fixture 與 live guard 載入，但屬產品而非測試碼，
是否納入凍結集合待編排者裁決（SPEC-GAP），本檔先排除並明列。

本檔為 core_portable、memory_only：只讀原始碼 AST 與替身 repo，不啟動任何 daemon 或真的 pytest 子行程。
"""
from __future__ import annotations

import ast
import dataclasses
import importlib
import json
from pathlib import Path
from typing import Any

import pytest

import fakes_suites as fs
import fakes_suites_blackbox as fb
import stage3_fakes as fakes
import test_stage3_ab_manifest as t3
from tools.stage3 import ab_manifest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
NOW = "2026-12-12T00:00:00+00:00"
BB = fb.PLAIN_BB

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
# 產品碼：不屬測試碼凍結範圍（SPEC-GAP：是否納入由編排者裁決）。
_PRODUCT = ("sw_core/", "serialwrap.py", "serialwrapd.py")
# 位於 tests/contract_blackbox 之外、選定 57 案在 pytest session 內 import、依路徑載入或以子行程執行的
# repo 內 Python 測試碼（審查 STAGE3-81fd77b-2 點名三檔，其餘為本輪補查）。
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


# ---------------------------------------------------------------- 1. 靜態 import／路徑載入閉包


def _resolve_module(module: str) -> str | None:
    parts = module.split(".")
    for root in _IMPORT_ROOTS:
        base = (REPO_ROOT / root).joinpath(*parts)
        for candidate in (base.with_suffix(".py"), base / "__init__.py"):
            if candidate.is_file():
                return candidate.resolve().relative_to(REPO_ROOT).as_posix()
    return None


def _string_chain(node: ast.AST) -> list[str]:
    """``a / "x" / "y"`` 路徑鏈中的字串常數（非字串的節點不貢獻）。"""
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        return _string_chain(node.left) + _string_chain(node.right)
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return [node.value]
    return []


def _path_literals(tree: ast.AST) -> set[str]:
    """以路徑鏈或含 ``/`` 的字串常數指向 ``.py`` 檔的候選相對路徑。"""
    found: set[str] = set()
    for node in ast.walk(tree):
        chain: list[str] = []
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            chain = _string_chain(node)
        elif isinstance(node, ast.Constant) and isinstance(node.value, str) and "/" in node.value:
            chain = [node.value]
        candidate = "/".join(part.strip("/") for part in chain if part.strip("/"))
        if candidate.endswith(".py") and not candidate.startswith("/"):
            found.add(candidate)
    return found


def _resolve_path(candidate: str, owner: Path) -> str | None:
    for base in (REPO_ROOT, owner.parent, *owner.parents):
        path = base / candidate
        try:
            if path.is_file():
                resolved = path.resolve()
                if REPO_ROOT in resolved.parents:
                    return resolved.relative_to(REPO_ROOT).as_posix()
        except OSError:
            continue
        if base == REPO_ROOT.parent:
            break
    return None


def _runtime_start() -> list[str]:
    selected = {fb.source_ref_of(case_id).split("::", 1)[0] for case_id in fb.blackbox_case_ids()}
    helpers = {
        path.relative_to(REPO_ROOT).as_posix()
        for path in (REPO_ROOT / "tests" / "contract_blackbox").rglob("*.py")
        if "__pycache__" not in path.parts and not path.name.startswith("test_")
    }
    return sorted({*_CONFTESTS, *selected, *helpers})


def _runtime_closure() -> set[str]:
    """選定 57 案的 pytest session 載入或執行的 repo 內 Python 檔（不遞迴進產品碼）。"""
    seen: set[str] = set()
    todo = _runtime_start()
    while todo:
        rel = todo.pop()
        if rel in seen:
            continue
        seen.add(rel)
        if _is_product(rel):
            continue
        owner = REPO_ROOT / rel
        tree = ast.parse(owner.read_text(encoding="utf-8"), filename=rel)
        for node in ast.walk(tree):
            modules: list[str] = []
            if isinstance(node, ast.Import):
                modules = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
                modules = [node.module, *(f"{node.module}.{alias.name}" for alias in node.names)]
            for module in modules:
                target = _resolve_module(module)
                if target is not None and target not in seen:
                    todo.append(target)
        for candidate in _path_literals(tree):
            target = _resolve_path(candidate, owner)
            if target is not None and target not in seen:
                todo.append(target)
    return seen


def test_blackbox_frozen_set_covers_runtime_import_closure():
    closure = _runtime_closure()
    outside = {rel for rel in closure if not rel.startswith("tests/contract_blackbox/") and not _is_product(rel)}
    for rel in RUNTIME_DEPENDENCIES:
        assert (REPO_ROOT / rel).exists(), rel
        if (REPO_ROOT / rel).is_file():
            assert rel in outside, f"{rel} 已不在執行期閉包內，RUNTIME_DEPENDENCIES 過期"
    listed_trees = tuple(rel for rel in RUNTIME_DEPENDENCIES if (REPO_ROOT / rel).is_dir())
    unlisted = sorted(rel for rel in outside if not _covered(rel, listed_trees, RUNTIME_DEPENDENCIES))
    assert not unlisted, f"執行期閉包出現 RUNTIME_DEPENDENCIES 未列的依賴：{unlisted}"
    trees, files = _required()
    uncovered = sorted(rel for rel in outside if not _covered(rel, trees, files))
    assert not uncovered, f"contract-blackbox 執行期載入、但 adapter 未要求凍結的 repo 測試碼：{uncovered}"


# ---------------------------------------------------------------- 2. 未宣告 → 任何 pytest 前 INFRA


@pytest.fixture(scope="module")
def blackbox_template(tmp_path_factory: pytest.TempPathFactory) -> Path:
    repo = tmp_path_factory.mktemp("bb-frozen-template") / "repo"
    fb.blackbox_manifest(repo, case_ids=[BB])
    return repo


def _run_side(repo: Path, out: Path, *, drop: str) -> tuple[Any, fb.BlackboxRunner]:
    m = ab_manifest.load_manifest(repo / "ab-manifest.json", repo_root=repo)
    kept = tuple(item for item in m.tools if item.path != drop)
    assert len(kept) == len(m.tools) - 1, f"替身 manifest 未宣告 {drop}"
    m = dataclasses.replace(m, tools=kept)
    side = next(side for side in m.sides if side.label == "B")
    inst = fs.make_instance(m, side, round=1, base_dir=out)
    runner, _blackbox, _functest = fb.combined_runner(repo)
    suites = importlib.import_module("tools.stage3.suites")
    _adapter()
    result = suites.run_side(m, side, inst, run=runner, spawn=runner.spawn, now=lambda: NOW,
                             probe=fs.RecordingProbe())
    return result, runner


@pytest.mark.parametrize("rel", RUNTIME_DEPENDENCIES + tuple(fb.BLACKBOX_TOOL_TREES))
def test_blackbox_undeclared_runtime_dependency_fails_closed_before_pytest(blackbox_template, tmp_path, rel):
    repo = tmp_path / "repo"
    import shutil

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


@pytest.mark.parametrize("rel", RUNTIME_DEPENDENCIES)
def test_blackbox_runtime_dependency_drift_rejected_by_t3_with_required_set_only(tmp_path, rel):
    trees, files = _required()
    # manifest schema 對 L1.5 本身另要求的三棵樹（``ab_manifest.schema.json`` 的 tools ``contains``）。
    trees = tuple(dict.fromkeys(("tools/stage3", "tools/uart_stdio_bridge", "func-test", *trees)))
    path = fakes.write_ab_manifest(tmp_path)
    for tree in trees:
        _write_stub(tmp_path, tree, tree=True)
    for file in files:
        _write_stub(tmp_path, file, tree=False)
    _write_stub(tmp_path, rel, tree=rel.startswith("tools/"))
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc["tools"] = [{"path": tree, "tree_sha256": fakes.tree_sha256(tmp_path / tree)} for tree in trees]
    doc["tools"] += [{"path": file, "sha256": fakes.sha256_file(tmp_path / file)} for file in files]
    path.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    manifest = t3._load(path)
    assert t3._verify(manifest, tmp_path) == [], "替身基準本身必須通過 T3"
    _drift(tmp_path, rel)
    violations = t3._verify(manifest, tmp_path)
    assert any(rel in violation and "mismatch" in violation for violation in violations), (
        f"只以 adapter 必要集合宣告時，{rel} 的內容偏離必須被 T3 拒絕：{violations}"
    )
