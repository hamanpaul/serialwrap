"""`scripts/ci/cargo_coverage.py`：以 libtest 輸出核對每支 cargo 測試恰好執行一次。"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable]

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.ci import cargo_coverage as cc  # noqa: E402

EXPECTED = {
    "target/debug/deps/sw_core-aa": ["mod_a::one", "mod_a::two", "slow::ignored_case"],
    "target/debug/deps/wal-bb": ["rotates", "panics"],
    "target/debug/deps/empty-cc": [],
    "doc:sw_core": [f"crates/sw-core/src/lib.rs - parse (line {n})" for n in (12, 20, 31)],
    "doc:sw_proto": [],
}
# 真實輸出的形狀：cargo 的 Running 行帶 ANSI 色碼、should panic 註記、ignored 附理由、doc-tests、與測試無關的雜訊。
LOG = """\
\x1b[1m\x1b[92m    Finished\x1b[0m `test` profile [unoptimized + debuginfo] target(s) in 1.0s
\x1b[1m\x1b[92m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/sw_core-aa)

running 3 tests
test mod_a::two ... ok
雜訊：子行程直接寫到 stdout 的一行
test slow::ignored_case ... ignored, 需要裝置
test mod_a::one ... ok

test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s

     Running tests/wal.rs (target/debug/deps/wal-bb)

running 2 tests
test panics - should panic ... ok
test rotates ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s

     Running tests/empty.rs (target/debug/deps/empty-cc)

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests sw_core

running 3 tests
test crates/sw-core/src/lib.rs - parse (line 31) - compile fail ... ok
test crates/sw-core/src/lib.rs - parse (line 20) - compile ... ok
test crates/sw-core/src/lib.rs - parse (line 12) ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s

   Doc-tests sw_proto

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
"""


@pytest.mark.memory_only
def test_complete_output_is_accepted():
    problems, checked = cc.verify(cc.parse_log(LOG), EXPECTED)
    assert problems == []
    assert checked == 8


WAL = LOG[LOG.index("     Running tests/wal.rs"):LOG.index("     Running tests/empty.rs")]
MUTATIONS = {
    "test-not-run": lambda: LOG.replace("test rotates ... ok\n", "").replace("2 passed; 0 failed; 0 ignored", "1 passed; 0 failed; 0 ignored"),
    "result-line-lost": lambda: LOG.replace("test rotates ... ok\n", ""),
    "test-twice": lambda: LOG.replace("test rotates ... ok\n", "test rotates ... ok\ntest rotates ... ok\n"),
    "unknown-test": lambda: LOG.replace("test rotates ... ok", "test other ... ok"),
    "failed": lambda: LOG.replace("test rotates ... ok", "test rotates ... FAILED"),
    "filtered": lambda: LOG.replace("2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", "2 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out"),
    "binary-missing": lambda: LOG.replace(WAL, ""),
    "binary-twice": lambda: LOG.replace(WAL, WAL + WAL),
    "binary-unexpected": lambda: LOG.replace(WAL, WAL + WAL.replace("wal-bb", "wal-old")),
    "binary-died": lambda: LOG.replace(WAL, WAL[:WAL.index("test result:")]),
    "doctest-renamed": lambda: LOG.replace("parse (line 12) ... ok", "parse (line 99) ... ok"),
    "doctests-missing": lambda: LOG[:LOG.index("   Doc-tests sw_core")],
    "empty-log": lambda: "",
}


@pytest.mark.memory_only
@pytest.mark.parametrize("name", sorted(MUTATIONS))
def test_incomplete_or_repeated_output_is_rejected(name):
    text = MUTATIONS[name]()
    assert text != LOG
    assert cc.verify(cc.parse_log(text), EXPECTED)[0]


@pytest.mark.memory_only
def test_no_expected_binaries_is_rejected():
    assert cc.verify([], {})[0]


@pytest.mark.process_rpc
def test_expected_set_comes_from_cargo_and_each_binary(tmp_path, monkeypatch):
    """預期集合：cargo 的 compiler-artifact（只取測試 profile 的執行檔）＋各執行檔 `--list`；取不到就報錯，不當成空集合。"""
    repo = tmp_path / "repo"
    (repo / "target").mkdir(parents=True)
    listing = "a::one: test\na: b: test\nbench_x: benchmark\n\n2 tests, 1 benchmark\n"
    argv_log = tmp_path / "argv.txt"

    def fake_run(argv, cwd, *, merge_stderr=False):
        if argv[0] == "cargo":
            argv_log.write_text(json.dumps(argv), encoding="utf-8")
            rows = [
                {"reason": "compiler-artifact", "executable": str(repo / "target/x-1"), "profile": {"test": True}, "manifest_path": str(repo / "Cargo.toml")},
                {"reason": "compiler-artifact", "executable": str(repo / "target/bin"), "profile": {"test": False}, "manifest_path": str(repo / "Cargo.toml")},
                {"reason": "compiler-artifact", "executable": None, "profile": {"test": True}, "manifest_path": str(repo / "Cargo.toml")},
                {"reason": "build-finished", "success": True},
            ]
            return "\n".join(json.dumps(row) for row in rows) + "\n"
        assert Path(argv[0]) == repo / "target/x-1" and argv[1:] == ["--list", "--format", "terse"] and cwd == repo
        return listing

    monkeypatch.setattr(cc, "_run", fake_run)
    assert cc.expected_tests(["--workspace", "--all-features"], repo) == {"target/x-1": ["a::one", "a: b"]}
    assert json.loads(argv_log.read_text(encoding="utf-8")) == ["cargo", "test", "--no-run", "--message-format=json", "--workspace", "--all-features"]

    def fake_doc_run(argv, cwd, *, merge_stderr=False):
        assert argv == ["cargo", "test", "--doc", "--workspace", "--", "--list", "--format", "terse"] and merge_stderr
        return "\x1b[1m\x1b[92m   Doc-tests\x1b[0m sw_core\nsrc/lib.rs - a::b (line 3): test\n   Doc-tests sw_proto\n"

    monkeypatch.setattr(cc, "_run", fake_doc_run)
    assert cc.expected_doctests(["--workspace"], repo) == {"doc:sw_core": ["src/lib.rs - a::b (line 3)"], "doc:sw_proto": []}
    monkeypatch.undo()
    with pytest.raises(cc.CoverageError):
        cc._run([sys.executable, "-c", "raise SystemExit(3)"], tmp_path)


@pytest.mark.process_rpc
def test_cli_fails_when_cargo_is_unavailable(tmp_path):
    log = tmp_path / "cargo.log"
    log.write_text(LOG, encoding="utf-8")
    empty = tmp_path / "bin"
    empty.mkdir()
    run = subprocess.run(
        [sys.executable, str(ROOT / "scripts/ci/cargo_coverage.py"), "--log", str(log), "--", "--workspace"],
        env={**os.environ, "PATH": str(empty), "PYTHONUTF8": "1"}, capture_output=True, text=True, encoding="utf-8", timeout=60,
    )
    assert run.returncode == 1 and "核對失敗" in run.stdout, run.stdout + run.stderr
