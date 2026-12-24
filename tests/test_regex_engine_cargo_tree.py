"""單一套件解析時 regex-automata 的特徵集合（v053 裁決「執行檔瘦身」R2／R3）。

`cargo build -p sw-cli` 與 `cargo build -p sw-daemon` 各自解析特徵（resolver 2 不合併未選取的成員）：CLI 只留 PikeVM，
daemon 另開 lazy DFA 與字面前置過濾（R6 停損第一步，不新增比對引擎）；`regex-automata` 直接相依（`pyre/line.rs`）與
fancy-regex 的 `perf` 都不得把完整 DFA、backtrack 等引擎帶回來。
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]

ENGINES_NEVER_WANTED = {"dfa", "dfa-build", "dfa-search", "dfa-onepass", "nfa-backtrack", "nfa"}
LITERAL_PREFILTER = {"perf", "perf-literal", "perf-literal-substring", "perf-literal-multisubstring", "perf-inline"}


@pytest.fixture(autouse=True)
def _cargo():
    if shutil.which("cargo") is None:
        if os.environ.get("SW_REQUIRE_CARGO") == "1":
            pytest.fail("SW_REQUIRE_CARGO=1 但找不到 cargo（證據不足，非 PASS）")
        pytest.skip("cargo 不存在（證據不足，非 PASS）")


def _tree_command(*packages: str) -> list[str]:
    command = ["cargo", "tree", "--locked", "--offline", "--edges", "features", "--invert", "regex-automata", "--prefix", "none"]
    for package in packages:
        command += ["-p", package]
    return command


def _tree_features(*packages: str) -> set[str]:
    done = subprocess.run(_tree_command(*packages), cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    assert done.returncode == 0, done.stderr
    return set(re.findall(r'^regex-automata feature "([^"]+)"', done.stdout, re.M))


def test_cli_resolves_only_the_pikevm_engine():
    features = _tree_features("sw-cli")
    assert {"nfa-pikevm", "meta"} <= features
    assert not features & ({"hybrid"} | ENGINES_NEVER_WANTED | LITERAL_PREFILTER), sorted(features)


def test_daemon_resolves_lazy_dfa_with_literal_prefilter_pikevm_fallback_and_nothing_heavier():
    features = _tree_features("sw-daemon")
    assert {"hybrid", "nfa-pikevm", "meta", "perf-literal"} <= features
    assert not features & ENGINES_NEVER_WANTED, sorted(features)


def test_cargo_tree_does_not_require_a_warm_registry_cache():
    """乾淨的 hosted Windows 在跑 pytest 之前沒有 cargo fetch／build，`CARGO_HOME` 裡沒有 crates.io 索引；
    `--offline` 會讓 cargo tree 在那裡失敗（V053-14473df-2）。保留 `--locked`：版本仍由 Cargo.lock 決定。"""
    command = _tree_command("sw-cli")
    assert "--offline" not in command
    assert "--locked" in command
