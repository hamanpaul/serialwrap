"""`scripts/ci/cargo_coverage.py`：以 libtest 輸出核對每支 cargo 測試恰好執行一次，且 ignored 的測試逐支列在清單裡。"""
from __future__ import annotations

import importlib.util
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
from scripts.ci import exclusions  # noqa: E402

EXPECTED = {
    "target/debug/deps/sw_core-aa": cc.Target("sw-core::sw_core", ["mod_a::one", "mod_a::two", "slow::ignored_case"]),
    "target/debug/deps/wal-bb": cc.Target("sw-core::wal", ["rotates", "panics"]),
    "target/debug/deps/empty-cc": cc.Target("sw-core::empty", []),
    "doc:sw_core": cc.Target("sw_core::doc", [f"crates/sw-core/src/lib.rs - parse (line {n})" for n in (12, 20, 31)]),
    "doc:sw_proto": cc.Target("sw_proto::doc", []),
}
IGNORED = {"cargo:sw-core::sw_core::slow::ignored_case"}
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
    problems, checked = cc.verify(cc.parse_log(LOG), EXPECTED, IGNORED)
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
    assert cc.verify(cc.parse_log(text), EXPECTED, IGNORED)[0]


@pytest.mark.memory_only
def test_no_expected_binaries_is_rejected():
    assert cc.verify([], {}, set())[0]


@pytest.mark.memory_only
def test_ignored_tests_must_match_the_reviewed_list_exactly():
    """已登記的測試被加上 #[ignore] 時 cargo 照樣成功；不在清單內就必須失敗，清單過期也必須失敗。"""
    newly_ignored = LOG.replace("test rotates ... ok", "test rotates ... ignored, 暫時停用").replace(
        "2 passed; 0 failed; 0 ignored", "1 passed; 0 failed; 1 ignored")
    problems, _checked = cc.verify(cc.parse_log(newly_ignored), EXPECTED, IGNORED)
    assert len(problems) == 1 and "cargo:sw-core::wal::rotates" in problems[0]
    listed = IGNORED | {"cargo:sw-core::wal::rotates"}
    assert cc.verify(cc.parse_log(newly_ignored), EXPECTED, listed)[0] == []
    problems, _checked = cc.verify(cc.parse_log(LOG), EXPECTED, listed)
    assert len(problems) == 1 and "cargo:sw-core::wal::rotates" in problems[0] and "更新清單" in problems[0]


@pytest.mark.memory_only
def test_committed_ignored_list_is_wellformed():
    tests = exclusions.load(ROOT / "scripts/ci/cargo_ignored.json")
    assert tests and all(name.startswith("cargo:sw-") and name.count("::") >= 2 for name in tests)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("package_id", "name"),
    [
        ("path+file:///repo/crates/sw-core#0.5.2", "sw-core"),
        ("path+file:///repo/crates/dir#sw-core@0.5.2", "sw-core"),
        ("sw-core 0.5.2 (path+file:///repo/crates/sw-core)", "sw-core"),
    ],
)
def test_package_name_matches_the_l1_collector(package_id, name):
    """清單的 nodeid 與 L1 鎖同格式，套件名規則不得與既有收集器分岔。"""
    spec = importlib.util.spec_from_file_location("ci_cov_l1", ROOT / "scripts/rust/cargo_l1_results.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    try:
        spec.loader.exec_module(module)
        assert cc._package_name(package_id) == module._package_name(package_id) == name
    finally:
        sys.modules.pop(spec.name, None)


@pytest.mark.memory_only
def test_result_split_by_stderr_output_still_counts():
    """libtest 先印名稱、再印結果；其他執行緒直接寫 stderr 的訊息會插在中間，把結果擠到下一行。"""
    split = LOG.replace("test mod_a::two ... ok\n", "test mod_a::two ... WAL append 寫入失敗：[Errno 28] No space\nWAL append 第二行\nok\n")
    newline = LOG.replace("test mod_a::two ... ok\n", "test mod_a::two ... \n訊息以換行開頭\nok\n")
    glued = LOG.replace("test mod_a::two ... ok\n", "test mod_a::two ... okWAL 目錄 /w 消失，已重建並續寫\n\n")
    assert split != LOG != newline and glued != LOG
    assert cc.parse_log(glued) == cc.parse_log(LOG)
    assert cc.parse_log(split) == cc.parse_log(newline) == cc.parse_log(LOG)


@pytest.mark.memory_only
def test_split_result_is_not_guessed():
    """名稱之後沒有單獨一行的結果：不得補成通過，照樣被核對抓到；沒有名稱的 `ok` 也不算。"""
    lost = LOG.replace("test mod_a::two ... ok\n", "test mod_a::two ... WAL append 寫入失敗\n")
    names = [name for name, _ in cc.parse_log(lost)[0].tests]
    assert "mod_a::two" not in names and "mod_a::one" in names
    stray = LOG.replace("test mod_a::two ... ok\n", "test mod_a::two ... ok\nok\n")
    assert cc.parse_log(stray) == cc.parse_log(LOG)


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
                {"reason": "compiler-artifact", "executable": str(repo / "target/x-1"), "profile": {"test": True}, "manifest_path": str(repo / "Cargo.toml"),
                 "package_id": "path+file:///r/crates/sw-core#0.5.2", "target": {"name": "wal"}},
                {"reason": "compiler-artifact", "executable": str(repo / "target/bin"), "profile": {"test": False}, "manifest_path": str(repo / "Cargo.toml")},
                {"reason": "compiler-artifact", "executable": None, "profile": {"test": True}, "manifest_path": str(repo / "Cargo.toml")},
                {"reason": "build-finished", "success": True},
            ]
            return "\n".join(json.dumps(row) for row in rows) + "\n"
        assert Path(argv[0]) == repo / "target/x-1" and argv[1:] == ["--list", "--format", "terse"] and cwd == repo
        return listing

    monkeypatch.setattr(cc, "_run", fake_run)
    assert cc.expected_tests(["--workspace", "--all-features"], repo) == {"target/x-1": cc.Target("sw-core::wal", ["a::one", "a: b"])}
    assert json.loads(argv_log.read_text(encoding="utf-8")) == ["cargo", "test", "--no-run", "--message-format=json", "--workspace", "--all-features"]

    def fake_doc_run(argv, cwd, *, merge_stderr=False):
        assert argv == ["cargo", "test", "--doc", "--workspace", "--", "--list", "--format", "terse"] and merge_stderr
        return "\x1b[1m\x1b[92m   Doc-tests\x1b[0m sw_core\nsrc/lib.rs - a::b (line 3): test\n   Doc-tests sw_proto\n"

    monkeypatch.setattr(cc, "_run", fake_doc_run)
    assert cc.expected_doctests(["--workspace"], repo) == {
        "doc:sw_core": cc.Target("sw_core::doc", ["src/lib.rs - a::b (line 3)"]), "doc:sw_proto": cc.Target("sw_proto::doc", [])}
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
        [sys.executable, str(ROOT / "scripts/ci/cargo_coverage.py"), "--log", str(log),
         "--expect-ignored", str(ROOT / "scripts/ci/cargo_ignored.json"), "--", "--workspace"],
        env={**os.environ, "PATH": str(empty), "PYTHONUTF8": "1"}, capture_output=True, text=True, encoding="utf-8", timeout=60,
    )
    assert run.returncode == 1 and "核對失敗" in run.stdout, run.stdout + run.stderr
