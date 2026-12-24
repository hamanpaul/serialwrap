"""執行檔 regex 引擎核對器（v053 裁決 R2／R3）的守門測試。

daemon 留 lazy DFA＋字面前置過濾（R6 停損第一步）＋PikeVM、CLI 只留 PikeVM；兩支必須分開建置，建包時以 `scripts/rust/check_regex_engine.py`
核對各自的內嵌標記與引擎程式碼。這裡用合成的位元組檔驗證核對器本身：該擋的都擋下，且不因檔名或路徑格式放行。
"""
from __future__ import annotations

import importlib.util
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/rust/check_regex_engine.py"
pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]

HYBRID = b"/cargo/registry/src/index/regex-automata-0.4.18/src/hybrid/dfa.rs"
FULL_DFA = b"/cargo/registry/src/index/regex-automata-0.4.18/src/dfa/dense.rs"
BACKTRACK = b"/cargo/registry/src/index/regex-automata-0.4.18/src/nfa/thompson/backtrack.rs"
PIKEVM = b"/cargo/registry/src/index/regex-automata-0.4.18/src/nfa/thompson/pikevm.rs"
PREFILTER = b"/cargo/registry/src/index/aho-corasick-1.1.5/src/ahocorasick.rs\x00/cargo/registry/src/index/memchr-2.8.3/src/memmem/mod.rs"
# Rust 標準函式庫自帶的 memchr（backtrace 的 object 相依）：任何執行檔、含剝除前的除錯資訊都可能有，不是 perf 的證據。
STD_MEMCHR = b"/rust/deps/memchr-2.7.6/src/lib.rs"
LAZY_MARKER = b"SW-REGEX-ENGINE=lazy-dfa+perf+pikevm;"
OLD_LAZY_MARKER = b"SW-REGEX-ENGINE=lazy-dfa+pikevm;"  # R6 之前的 daemon 標記：現在不得放行
PIKE_MARKER = b"SW-REGEX-ENGINE=pikevm;"


def _load():
    spec = importlib.util.spec_from_file_location("check_regex_engine", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _blob(*parts: bytes) -> bytes:
    return b"\x7fELF\x00padding\x00" + b"\x00".join(parts) + b"\x00tail"


def _write(tmp_path: Path, name: str, data: bytes) -> Path:
    path = tmp_path / name
    path.write_bytes(data)
    return path


def _run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True, encoding="utf-8")


def test_daemon_with_lazy_dfa_and_cli_with_pikevm_pass(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, HYBRID, PREFILTER, PIKEVM))
    cli = _write(tmp_path, "serialwrap", _blob(PIKE_MARKER, PIKEVM))
    done = _run("--binary", str(daemon), "--binary", str(cli))
    assert done.returncode == 0, done.stderr
    assert "2 個執行檔" in done.stdout


def test_windows_names_are_recognised(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd.exe", _blob(LAZY_MARKER, HYBRID, PREFILTER))
    cli = _write(tmp_path, "serialwrap.exe", _blob(PIKE_MARKER))
    assert _run("--binary", str(daemon), "--binary", str(cli)).returncode == 0


def test_daemon_marked_pikevm_is_rejected(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd", _blob(PIKE_MARKER, PIKEVM))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1
    assert "pikevm" in done.stderr and "lazy-dfa+perf+pikevm" in done.stderr


def test_daemon_marked_pikevm_but_carrying_lazy_dfa_is_rejected(tmp_path: Path):
    """標記說 PikeVM 但 lazy DFA 其實在裡面：標記與結構證據不符，仍須擋下。"""
    daemon = _write(tmp_path, "serialwrapd", _blob(PIKE_MARKER, HYBRID))
    assert _run("--binary", str(daemon)).returncode == 1


def test_cli_marked_lazy_dfa_is_rejected(tmp_path: Path):
    cli = _write(tmp_path, "serialwrap", _blob(LAZY_MARKER, HYBRID))
    done = _run("--binary", str(cli))
    assert done.returncode == 1
    assert "lazy-dfa+perf+pikevm" in done.stderr and "必須是 pikevm" in done.stderr


def test_cli_marked_pikevm_but_carrying_lazy_dfa_is_rejected(tmp_path: Path):
    """feature 被合併的典型情況：標記沒變，引擎卻從別的相依路徑被帶進 CLI。"""
    cli = _write(tmp_path, "serialwrap", _blob(PIKE_MARKER, HYBRID))
    done = _run("--binary", str(cli))
    assert done.returncode == 1
    assert "lazy-dfa" in done.stderr and "分開建置" in done.stderr


@pytest.mark.parametrize("extra,name", [(FULL_DFA, "full-dfa"), (BACKTRACK, "backtrack")])
@pytest.mark.parametrize("filename,marker", [("serialwrap", PIKE_MARKER), ("serialwrapd", LAZY_MARKER)])
def test_full_dfa_and_backtrack_are_rejected_in_both_roles(tmp_path: Path, filename: str, marker: bytes, extra: bytes, name: str):
    parts = [marker, extra] + ([HYBRID, PREFILTER] if filename == "serialwrapd" else [])
    done = _run("--binary", str(_write(tmp_path, filename, _blob(*parts))))
    assert done.returncode == 1
    assert name in done.stderr


def test_daemon_marked_lazy_dfa_without_the_engine_code_is_rejected(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, PREFILTER, PIKEVM))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1
    assert "缺少 lazy-dfa" in done.stderr


def test_daemon_without_the_literal_prefilter_is_rejected(tmp_path: Path):
    """R6 之後 daemon 必須帶字面前置過濾：標記與 lazy DFA 都在，但 aho-corasick／memchr 不在就擋下。"""
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, HYBRID, PIKEVM))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1
    assert "缺少 literal-prefilter" in done.stderr


def test_daemon_with_the_pre_r6_marker_is_rejected(tmp_path: Path):
    """舊標記（只有 lazy DFA、沒有 perf）不得放行：標記與建置設定要一起前進。"""
    daemon = _write(tmp_path, "serialwrapd", _blob(OLD_LAZY_MARKER, HYBRID, PREFILTER))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1
    assert "lazy-dfa+pikevm" in done.stderr and "lazy-dfa+perf+pikevm" in done.stderr


def test_cli_carrying_the_literal_prefilter_is_rejected(tmp_path: Path):
    """CLI 不開 perf：標記說 pikevm、aho-corasick 卻在裡面，代表 perf 被合併進來。"""
    cli = _write(tmp_path, "serialwrap", _blob(PIKE_MARKER, PIKEVM, PREFILTER))
    done = _run("--binary", str(cli))
    assert done.returncode == 1
    assert "literal-prefilter" in done.stderr and "分開建置" in done.stderr


def test_standard_library_memchr_is_not_evidence_of_the_prefilter(tmp_path: Path):
    """標準函式庫自帶 memchr（版本號與 regex-automata 用的不同），CLI 帶著它仍是合法的只有 PikeVM。
    實測：mkbundle 第一次核對的是帶除錯資訊的 cargo 原檔，裡面就有這條路徑。"""
    cli = _write(tmp_path, "serialwrap", _blob(PIKE_MARKER, PIKEVM, STD_MEMCHR))
    assert _run("--binary", str(cli)).returncode == 0
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, HYBRID, STD_MEMCHR))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1 and "缺少 literal-prefilter" in done.stderr


@pytest.mark.parametrize("filename", ["serialwrap", "serialwrapd"])
def test_binary_without_marker_is_rejected(tmp_path: Path, filename: str):
    """沒有標記（例如起點版本的執行檔）不得放行。"""
    done = _run("--binary", str(_write(tmp_path, filename, _blob(HYBRID, PIKEVM))))
    assert done.returncode == 1
    assert "沒有 regex 引擎標記" in done.stderr


def test_two_different_markers_in_one_binary_are_rejected(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, PIKE_MARKER, HYBRID, PREFILTER))
    assert _run("--binary", str(daemon)).returncode == 1


def test_identical_markers_repeated_are_accepted(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, LAZY_MARKER, HYBRID, PREFILTER))
    assert _run("--binary", str(daemon)).returncode == 0


def test_unknown_file_name_needs_an_explicit_role(tmp_path: Path):
    path = _write(tmp_path, "renamed", _blob(PIKE_MARKER))
    assert _run("--binary", str(path)).returncode == 1
    assert _run("--binary", str(path), "--role", "cli").returncode == 0
    assert _run("--binary", str(path), "--role", "daemon").returncode == 1


def test_one_bad_binary_fails_the_whole_run(tmp_path: Path):
    good = _write(tmp_path, "serialwrapd", _blob(LAZY_MARKER, HYBRID, PREFILTER))
    bad = _write(tmp_path, "serialwrap", _blob(LAZY_MARKER, HYBRID))
    done = _run("--binary", str(good), "--binary", str(bad))
    assert done.returncode == 1
    assert str(bad.as_posix()) in done.stderr and str(good.as_posix()) not in done.stderr


def test_missing_file_is_an_error_not_a_pass(tmp_path: Path):
    assert _run("--binary", str(tmp_path / "serialwrap")).returncode == 1


def test_inspect_bytes_is_the_single_decision_point():
    module = _load()
    assert module.inspect_bytes(_blob(LAZY_MARKER, HYBRID, PREFILTER), "daemon") == []
    assert module.inspect_bytes(_blob(PIKE_MARKER), "cli") == []
    assert module.inspect_bytes(_blob(PIKE_MARKER), "daemon")
    assert module.inspect_bytes(_blob(LAZY_MARKER, HYBRID), "cli")


# ---- 原生 Windows 的路徑分隔符是反斜線（V053-14473df-1）：rustc 嵌進執行檔的 panic 位置字串在 Windows 原生建置上形如
# ---- `C:\Users\runneradmin\.cargo\registry\src\index.crates.io-<雜湊>\regex-automata-0.4.18\src\hybrid\dfa.rs`；
# ---- 核對器只認 `/` 的話，合法的原生 daemon 會被誤擋、帶了禁止引擎的原生 CLI 反而放行。
WIN_REG = rb"C:\Users\runneradmin\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f"
WIN_HYBRID = WIN_REG + rb"\regex-automata-0.4.18\src\hybrid\dfa.rs"
WIN_FULL_DFA = WIN_REG + rb"\regex-automata-0.4.18\src\dfa\dense.rs"
WIN_BACKTRACK = WIN_REG + rb"\regex-automata-0.4.18\src\nfa\thompson\backtrack.rs"
WIN_PIKEVM = WIN_REG + rb"\regex-automata-0.4.18\src\nfa\thompson\pikevm.rs"
WIN_PREFILTER = WIN_REG + rb"\aho-corasick-1.1.5\src\ahocorasick.rs"


def test_native_windows_daemon_with_backslash_paths_passes(tmp_path: Path):
    daemon = _write(tmp_path, "serialwrapd.exe", _blob(LAZY_MARKER, WIN_HYBRID, WIN_PREFILTER, WIN_PIKEVM))
    cli = _write(tmp_path, "serialwrap.exe", _blob(PIKE_MARKER, WIN_PIKEVM))
    done = _run("--binary", str(daemon), "--binary", str(cli))
    assert done.returncode == 0, done.stderr


@pytest.mark.parametrize("extra,name", [(WIN_HYBRID, "lazy-dfa"), (WIN_FULL_DFA, "full-dfa"), (WIN_BACKTRACK, "backtrack"), (WIN_PREFILTER, "literal-prefilter")])
def test_native_windows_cli_carrying_a_forbidden_engine_is_rejected(tmp_path: Path, extra: bytes, name: str):
    """結構核對在原生 Windows CLI 上不得失效：標記說 pikevm、禁止的引擎卻在裡面（引擎被合併）。"""
    cli = _write(tmp_path, "serialwrap.exe", _blob(PIKE_MARKER, WIN_PIKEVM, extra))
    done = _run("--binary", str(cli))
    assert done.returncode == 1
    assert name in done.stderr and "分開建置" in done.stderr


@pytest.mark.parametrize("extra,name", [(WIN_FULL_DFA, "full-dfa"), (WIN_BACKTRACK, "backtrack")])
def test_native_windows_daemon_carrying_a_forbidden_engine_is_rejected(tmp_path: Path, extra: bytes, name: str):
    daemon = _write(tmp_path, "serialwrapd.exe", _blob(LAZY_MARKER, WIN_HYBRID, WIN_PREFILTER, extra))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1 and name in done.stderr


@pytest.mark.parametrize("missing,name,present", [(WIN_HYBRID, "lazy-dfa", "literal-prefilter"), (WIN_PREFILTER, "literal-prefilter", "lazy-dfa")])
def test_native_windows_daemon_missing_a_required_engine_is_rejected(tmp_path: Path, missing: bytes, name: str, present: str):
    """只缺一件就只報那一件：另一件在反斜線路徑下要認得出來（不是整個都認不得）。"""
    parts = [part for part in (WIN_HYBRID, WIN_PREFILTER, WIN_PIKEVM) if part != missing]
    daemon = _write(tmp_path, "serialwrapd.exe", _blob(LAZY_MARKER, *parts))
    done = _run("--binary", str(daemon))
    assert done.returncode == 1 and f"缺少 {name}" in done.stderr
    assert f"缺少 {present}" not in done.stderr
