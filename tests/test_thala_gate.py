"""Thala worktree-exec gate「pytest-memory」的定義檔、入口與參數單元測試。

只檢查 gate 本身的契約（不在測試內執行真正的測試；唯一的 pytest.main 呼叫是 `--collect-only`）：
定義檔格式、package 宣告的模組存在、pytest 參數（含擁有者裁定的唯一路徑排除 IGNORE_GLOB 是否實際生效）、
exit 5 判失敗。整個子集在 Thala 容器內的實跑由 docs/thala-gate.md 的重現步驟涵蓋。
"""
from __future__ import annotations

import ast
import contextlib
import fnmatch
import importlib.util
import json
import os
import re
import runpy
import shutil
import sys
import tempfile
import types
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
GATE_ID = "pytest-memory"
DEFINITION = ROOT / ".thala" / "gates" / f"{GATE_ID}.json"
SHELL_CHARS = set(";|&<>$`'\"")
EXPECTED_KEYS = {
    "id", "revision", "how_to_execute", "required_environment",
    "evidence_surfaces", "ship_required", "implementation_paths",
}


@pytest.fixture(scope="module")
def definition() -> dict:
    return json.loads(DEFINITION.read_text(encoding="utf-8"))


@pytest.fixture()
def entry_dir(definition) -> Path:
    return (ROOT / definition["how_to_execute"].split()[0]).parent


@pytest.fixture(scope="module")
def gate():
    """以檔案路徑載入 gate 模組（不依賴 sys.path，也不污染 sys.modules）。"""
    path = ROOT / ".thala" / "gates" / "pytest_memory" / "serialwrap_thala_gate.py"
    spec = importlib.util.spec_from_file_location("serialwrap_thala_gate_under_test", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _env_lines(definition: dict) -> list[str]:
    return [line.strip() for line in definition["required_environment"].splitlines() if line.strip()]


def _packages(definition: dict) -> list[str]:
    return [line[len("package="):] for line in _env_lines(definition) if line.startswith("package=")]


def _evaluate(expression: str, marks: set[str]) -> bool:
    """以 Python 語意求值 marker 表達式（`-m` 表達式語法是其子集：and／or／not／名稱）。"""

    class _Marks(dict):
        def __missing__(self, key: str) -> bool:
            return key in marks

    return bool(eval(expression, {"__builtins__": {}}, _Marks()))  # noqa: S307 - 僅求值本檔給定的表達式


# ---- 定義檔 ----

def test_definition_parses_with_expected_fields(definition):
    assert set(definition) == EXPECTED_KEYS
    assert definition["id"] == GATE_ID == DEFINITION.stem
    assert definition["revision"] == 2
    assert definition["evidence_surfaces"] == ["base", "spec", "integration_tree"]
    assert definition["ship_required"] is True
    assert definition["implementation_paths"] == [
        ".thala/gates/pytest-memory.json", ".thala/gates/pytest_memory/"]


def test_definition_lives_at_first_level_of_gates_dir():
    assert DEFINITION.parent == ROOT / ".thala" / "gates"
    assert DEFINITION.is_file()


def test_how_to_execute_has_no_shell_characters(definition):
    command = definition["how_to_execute"]
    assert not (SHELL_CHARS & set(command)), f"how_to_execute 含 shell 字元：{command!r}"
    tokens = command.split()
    assert tokens, "how_to_execute 不得為空"
    assert not Path(tokens[0]).is_absolute(), "入口必須是相對路徑"
    assert (ROOT / tokens[0]).is_file()
    # -m 表達式含空白與 not，不能放在命令列（以空白切分會被拆開）；表達式只在模組內。
    assert "-m" not in tokens


def test_required_environment_declares_worktree_exec_and_two_packages(definition):
    lines = _env_lines(definition)
    assert "runner=worktree-exec" in lines
    assert sorted(_packages(definition)) == ["serialwrap_thala_gate", "sw_core"]
    assert all(line == "runner=worktree-exec" or line.startswith("package=") for line in lines)


def test_implementation_paths_exist(definition):
    for rel in definition["implementation_paths"]:
        assert (ROOT / rel).exists(), rel


# ---- package 宣告的模組都存在 ----

def test_declared_packages_exist(definition, entry_dir):
    """`sw_core` 位於 worktree 根（bootstrap 之後 sys.path 插入的目錄）；
    `serialwrap_thala_gate` 與入口同目錄（bootstrap 把 sys.path[0] 設為入口所在目錄）。"""
    assert (ROOT / "sw_core" / "__init__.py").is_file()
    assert (entry_dir / "serialwrap_thala_gate.py").is_file()
    assert set(_packages(definition)) == {"sw_core", "serialwrap_thala_gate"}


def test_run_py_only_imports_gate_module_and_exits_with_its_result(entry_dir):
    tree = ast.parse((entry_dir / "run.py").read_text(encoding="utf-8"))
    imported = {alias.name for node in ast.walk(tree) if isinstance(node, ast.Import) for alias in node.names}
    assert imported == {"sys", "serialwrap_thala_gate"}
    assert not any(isinstance(node, ast.ImportFrom) for node in ast.walk(tree))
    calls = [ast.unparse(node) for node in ast.walk(tree) if isinstance(node, ast.Call)]
    assert "sys.exit(serialwrap_thala_gate.main(sys.argv[1:]))" in calls
    # 入口除上列呼叫外不做事：不得有其他函式呼叫，避免入口檔含邏輯。
    assert sorted(calls) == sorted(["sys.exit(serialwrap_thala_gate.main(sys.argv[1:]))",
                                    "serialwrap_thala_gate.main(sys.argv[1:])"])


def test_gate_module_does_not_spawn_subprocesses(entry_dir):
    """gate 自己不得啟動子行程（Thala 會把 python／shell／PATH 上解析不到的執行檔記為 python 子行程）。"""
    source = (entry_dir / "serialwrap_thala_gate.py").read_text(encoding="utf-8")
    tree = ast.parse(source)
    imported = {alias.name.split(".")[0] for node in ast.walk(tree) if isinstance(node, ast.Import)
                for alias in node.names}
    imported |= {node.module.split(".")[0] for node in ast.walk(tree)
                 if isinstance(node, ast.ImportFrom) and node.module}
    assert not ({"subprocess", "multiprocessing", "pty", "socket", "asyncio"} & imported)
    called = {ast.unparse(node.func) for node in ast.walk(tree) if isinstance(node, ast.Call)}
    forbidden = {"os.system", "os.fork", "os.forkpty", "os.spawnv", "os.execv", "os.posix_spawn"}
    assert not (forbidden & called)


# ---- pytest 參數 ----

def test_pytest_args_are_fixed_and_correct(gate, tmp_path):
    basetemp = tmp_path / "bt"
    args = gate.build_pytest_args(basetemp)
    assert args[0] == "-q"
    i = args.index("-p")
    assert args[i + 1] == "no:cacheprovider"
    assert f"--basetemp={basetemp}" in args
    j = args.index("-m")
    assert args[j + 1] == gate.MARKER_EXPRESSION
    assert args[-1] == "tests/"
    assert args == ["-q", "-p", "no:cacheprovider", f"--basetemp={basetemp}",
                    f"--ignore-glob={gate.IGNORE_GLOB}", "-m", gate.MARKER_EXPRESSION, "tests/"]


# ---- 擁有者 2026-12-15 裁定的唯一路徑排除（Stage 3 A/B 工具測試；PR CI 跑全套補驗）----

OWNER_APPROVED_IGNORE_GLOB = "tests/test_stage3_*.py"
STAGE3_EXAMPLE = "tests/test_stage3_ab_runner.py"
# 巢狀 session 的額外參數。不載入 conftest：非套件的 conftest 會被 pytest 重新執行其模組層
# （重設 SERIALWRAP_* 隔離目錄的環境變數），結束時 pytest_sessionfinish 還會清除外層 session 共用的隔離目錄。
# （改用 --noconftest 後，子目錄 conftest 設定 sys.path 的模組會 import 失敗，所以下面的收集不 import 任何測試模組。）
NESTED_COLLECT_EXTRA_ARGS = ["--collect-only", "--noconftest", "--capture=sys"]


def _collect_module_paths(args: list[str]) -> tuple[pytest.ExitCode, list[Path]]:
    """在本行程內以 `pytest.main` 做 `--collect-only`，回傳 (結束碼, pytest 實際會收集的測試檔路徑)。

    以 `pytest_make_collect_report` 對每個測試模組回傳空的收集報告：pytest 自己走完目錄遞迴與
    `pytest_ignore_collect`（`--ignore-glob` 就在這裡生效），但不 import 任何測試模組——沒有 import 副作用、
    不污染 sys.modules，也不依賴平台。呼叫端須先把 cwd 切到 worktree 根（gate 的 TEST_PATH 與 IGNORE_GLOB 都是相對路徑）。
    """
    modules: list[Path] = []

    class _Collector:
        @pytest.hookimpl(tryfirst=True)
        def pytest_make_collect_report(self, collector):
            if isinstance(collector, pytest.Module):
                modules.append(Path(collector.path))
                return pytest.CollectReport(collector.nodeid, "passed", None, [])
            return None

    code = pytest.main([*args, *NESTED_COLLECT_EXTRA_ARGS], plugins=[_Collector()])
    return pytest.ExitCode(code), modules


@pytest.fixture(scope="module")
def gate_collected_modules(gate, tmp_path_factory):
    """以 gate 的真實參數、以及拿掉 `--ignore-glob` 的對照組，各對真實 `tests/` 收集一次測試檔清單。"""
    basetemp = tmp_path_factory.mktemp("collect") / "bt"
    args = gate.build_pytest_args(basetemp)
    control_args = [a for a in args if not a.startswith("--ignore-glob=")]
    assert len(control_args) == len(args) - 1
    with pytest.MonkeyPatch.context() as mp:
        mp.chdir(ROOT)
        return {"gate": _collect_module_paths(args), "control": _collect_module_paths(control_args)}


def test_ignore_glob_is_the_only_path_exclusion_and_matches_owner_ruling(gate, tmp_path):
    assert gate.IGNORE_GLOB == OWNER_APPROVED_IGNORE_GLOB
    args = gate.build_pytest_args(tmp_path / "bt")
    ignore_glob_args = [a for a in args if a == "--ignore-glob" or a.startswith("--ignore-glob=")]
    assert ignore_glob_args == [f"--ignore-glob={gate.IGNORE_GLOB}"]
    # 除這一條之外，不得有其他路徑／案例排除或縮小子集的選項；`-m` 也只能有一個（marker 表達式）。
    forbidden = ("--ignore", "--deselect", "-k", "--lf", "--ff", "--sw", "--last-failed", "--stepwise",
                 "--confcutdir", "--collect-only", "--co")
    for arg in args:
        if arg.startswith("--ignore-glob"):
            continue
        assert arg not in forbidden and not arg.startswith(("--ignore=", "--deselect=", "--ignore ")), arg
    assert args.count("-m") == 1
    # 測試路徑只有 tests/（沒有其他檔名／路徑清單）
    assert [a for a in args if not a.startswith("-") and (a.endswith("/") or a.endswith(".py"))] == ["tests/"]


def test_ignore_glob_matches_existing_stage3_files_with_pytest_semantics(gate, monkeypatch):
    """樣式必須比對得到現存檔：改名或搬移後排除會無聲失效，這裡先紅。

    與 pytest 相同：--ignore-glob 的相對樣式以 cwd 轉絕對路徑，再以 fnmatch 比對收集到的檔案絕對路徑。
    """
    monkeypatch.chdir(ROOT)
    pattern = os.path.abspath(gate.IGNORE_GLOB)  # pytest 的 absolutepath(x)：相對於 cwd 的絕對路徑
    stage3_files = sorted((ROOT / "tests").glob("test_stage3_*.py"))
    assert stage3_files, "tests/ 下已沒有 test_stage3_*.py：IGNORE_GLOB 排除不再需要，請連同文件一併移除"
    assert (ROOT / STAGE3_EXAMPLE).is_file()
    assert fnmatch.fnmatch(str(ROOT / STAGE3_EXAMPLE), pattern)
    for path in stage3_files:
        assert fnmatch.fnmatch(str(path), pattern), path
    # 不誤傷：只比對 tests/ 第一層的 test_stage3_ 開頭檔
    for other in (ROOT / "tests" / "test_thala_gate.py", ROOT / "tests" / "test_wal.py"):
        assert not fnmatch.fnmatch(str(other), pattern), other


def test_gate_args_collect_no_stage3_modules_but_keep_all_others(gate_collected_modules):
    """gate 的真實參數對真實 tests/ 做行程內 --collect-only：pytest 實際收集的測試檔不含任何 test_stage3_ 檔，
    且其他測試檔都還在；拿掉 --ignore-glob 的對照組則恰好多出現存的全部 test_stage3_*.py（排除確實來自該參數）。
    """
    code, gated = gate_collected_modules["gate"]
    control_code, control = gate_collected_modules["control"]
    for c in (code, control_code):
        # 沒有 import 任何測試模組所以沒有項目（exit 5）；其餘結束碼代表收集本身出錯（用法錯誤、內部錯誤等）。
        assert c in (pytest.ExitCode.OK, pytest.ExitCode.NO_TESTS_COLLECTED), c
    stage3_on_disk = {p.resolve() for p in (ROOT / "tests").glob("test_stage3_*.py")}
    assert stage3_on_disk, "tests/ 下已沒有 test_stage3_*.py"
    gated_set = {p.resolve() for p in gated}
    control_set = {p.resolve() for p in control}
    assert not [p for p in gated if p.name.startswith("test_stage3_")]
    assert stage3_on_disk <= control_set, "對照組（無 --ignore-glob）應收集到全部 test_stage3_*.py"
    assert gated_set == control_set - stage3_on_disk, "--ignore-glob 應恰好只排除 test_stage3_*.py，不多不少"
    # 仍有其他測試檔，包含本檔與一個無關檔（排除沒有把子集一併弄空）
    assert {ROOT / "tests" / "test_thala_gate.py", ROOT / "tests" / "test_state_path_injection.py"} <= gated_set
    assert len(gated_set) > 1


def test_docs_state_the_ignore_glob(gate):
    """文件與常數一致：docs/thala-gate.md 必須寫出排除樣式，不得只靠 marker 的舊敘述。"""
    text = (ROOT / "docs" / "thala-gate.md").read_text(encoding="utf-8")
    assert gate.IGNORE_GLOB in text
    assert "2026-12-15" in text
    assert "只靠 **marker** 選取" not in text


def test_marker_expression_selects_memory_only_and_excludes_the_rest(gate):
    expression = gate.MARKER_EXPRESSION
    excluded = {"process_rpc", "posix_pty", "windows_native", "windows_com",
                "physical_uart", "supervisor_runtime", "interactive_desktop"}
    assert set(gate.EXCLUDED_MARKERS) == excluded
    assert _evaluate(expression, {"memory_only"}) is True
    assert _evaluate(expression, {"memory_only", "core_portable"}) is True
    assert _evaluate(expression, {"memory_only", "posix_only"}) is True
    assert _evaluate(expression, {"core_portable"}) is False
    assert _evaluate(expression, set()) is False
    for name in sorted(excluded):
        assert _evaluate(expression, {"memory_only", name}) is False, name
        assert _evaluate(expression, {name}) is False, name


def test_marker_expression_uses_registered_marker_names(gate, request):
    """gate 用到的 marker 名稱都必須在 conftest 註冊（改名時此處先紅，避免子集無聲變空或變大）。"""
    registered = {line.split(":", 1)[0].split("(", 1)[0].strip() for line in request.config.getini("markers")}
    assert {"memory_only", *gate.EXCLUDED_MARKERS} <= registered


def test_basetemp_is_created_outside_worktree(gate):
    basetemp = gate.make_basetemp(ROOT)
    try:
        assert basetemp.is_dir()
        assert not gate.is_within(basetemp, ROOT)
    finally:
        os.rmdir(basetemp)


def test_basetemp_inside_worktree_is_rejected_and_cleaned(gate, tmp_path, monkeypatch):
    worktree = tmp_path / "wt"
    inside = worktree / "tmp"
    inside.mkdir(parents=True)
    monkeypatch.setattr(tempfile, "tempdir", str(inside))
    # make_basetemp 優先取 SHORT_TEMP_ROOTS（/tmp）而不看 TMPDIR；候選清單改指到 worktree 內，才會選到 worktree 內的根。
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(inside),))
    # 長度檢查另有測試；此處關掉，讓拒絕只可能來自「位於 worktree 內」這一條（否則 tmp_path 較長時，
    # 即使拿掉 worktree 檢查也會因長度過長而 raise，測試就測不到 worktree 語意）。
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: False)
    with pytest.raises(gate.GateError):
        gate.make_basetemp(worktree)
    assert list(inside.iterdir()) == []


# ---- basetemp 的短路徑規則（Thala 容器的 gate TMPDIR 很長；長度上限只在 POSIX 檢查）----
# 本節只用注入點（SHORT_TEMP_ROOTS、basetemp_limit_applies、tempfile.tempdir）驅動，不碰真實 /tmp，
# 也不改 os.name（pathlib 依它選 Path 類別），所以在 Windows 也能跑；真實 /tmp 與真實 POSIX 判斷的案例
# 在 tests/test_thala_gate_basetemp.py（posix_only）。

THALA_GATE_TMPDIR_SHAPE = "claim/candidate-test/j-0123456789abcdef@1/tmp"  # Thala 容器內 gate job 的 TMPDIR 形狀


def _use_long_tmpdir(monkeypatch, tmp_path) -> Path:
    """把 TMPDIR 與 tempfile.tempdir 指到 Thala 形狀的長路徑，回傳該目錄。"""
    long_tmp = tmp_path / THALA_GATE_TMPDIR_SHAPE
    long_tmp.mkdir(parents=True)
    monkeypatch.setenv("TMPDIR", str(long_tmp))
    monkeypatch.setattr(tempfile, "tempdir", str(long_tmp))
    return long_tmp


def test_basetemp_constants_are_named_and_sane(gate):
    assert gate.SHORT_TEMP_ROOTS and all(isinstance(root, str) for root in gate.SHORT_TEMP_ROOTS)
    assert gate.BASETEMP_PREFIX == "swg-"
    assert isinstance(gate.BASETEMP_MAX_BYTES, int) and 0 < gate.BASETEMP_MAX_BYTES <= 29


def test_short_temp_root_takes_first_usable_candidate(gate, tmp_path, monkeypatch):
    missing = tmp_path / "missing"
    a_file = tmp_path / "a-file"
    a_file.write_text("x", encoding="utf-8")
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(missing), str(a_file), str(first), str(second)))
    assert gate.short_temp_root() == str(first)  # 不存在與非目錄者跳過；多個可用時取排在前面的


def test_short_temp_root_falls_back_to_tempfile_gettempdir(gate, tmp_path, monkeypatch):
    fallback = tmp_path / "fallback"
    fallback.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(fallback))
    for candidates in ((), (str(tmp_path / "missing"),)):
        monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", candidates)
        assert gate.short_temp_root() == str(fallback)


def test_basetemp_is_created_under_selected_short_root_and_ignores_long_tmpdir(gate, tmp_path, monkeypatch):
    long_tmp = _use_long_tmpdir(monkeypatch, tmp_path)
    short_root = tmp_path / "s"
    short_root.mkdir()
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(short_root),))
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: False)  # 只驗證選根；長度另有測試
    basetemp = gate.make_basetemp(tmp_path / "wt")
    try:
        assert basetemp.parent == short_root
        assert basetemp.name.startswith(gate.BASETEMP_PREFIX)
        assert basetemp.is_dir()
        assert list(long_tmp.iterdir()) == []  # 長 TMPDIR 底下沒有建任何東西
    finally:
        shutil.rmtree(basetemp, ignore_errors=True)


def test_overlong_basetemp_is_rejected_and_cleaned_when_limit_applies(gate, tmp_path, monkeypatch):
    """候選根全部不可用、退回的 gettempdir() 是 Thala 形狀的超長路徑：POSIX 上必須 raise 且不留目錄。"""
    long_tmp = _use_long_tmpdir(monkeypatch, tmp_path)
    assert len(os.fsencode(long_tmp)) > gate.BASETEMP_MAX_BYTES  # 前提：這個 TMPDIR 本身就超過上限
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(tmp_path / "missing"),))
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: True)  # 注入「POSIX」，不改 os.name
    with pytest.raises(gate.GateError) as excinfo:
        gate.make_basetemp(tmp_path / "wt")
    message = str(excinfo.value)
    reported = int(re.search(r"長度 (\d+) bytes", message).group(1))
    assert reported > gate.BASETEMP_MAX_BYTES and reported > len(os.fsencode(long_tmp))  # 訊息帶實際長度
    assert f"上限 {gate.BASETEMP_MAX_BYTES} bytes" in message  # 與上限
    assert list(long_tmp.iterdir()) == []  # 已建的目錄先刪掉


def test_empty_short_roots_with_long_tmpdir_is_caught_by_the_length_check(gate, tmp_path, monkeypatch):
    """反例自測：把 SHORT_TEMP_ROOTS 清空、TMPDIR 又很長時，檢查必須抓得到（舊寫法就是這個形狀）。"""
    long_tmp = _use_long_tmpdir(monkeypatch, tmp_path)
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", ())
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: True)
    with pytest.raises(gate.GateError):
        gate.make_basetemp(tmp_path / "wt")
    assert list(long_tmp.iterdir()) == []


def test_long_basetemp_is_not_rejected_when_limit_does_not_apply(gate, tmp_path, monkeypatch):
    """非 POSIX（Windows）：Unix socket 路徑上限不適用，暫存路徑再長也不得 raise。"""
    long_tmp = _use_long_tmpdir(monkeypatch, tmp_path)
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", ())
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: False)
    basetemp = gate.make_basetemp(tmp_path / "wt")
    try:
        assert gate.is_within(basetemp, long_tmp)
        assert len(os.fsencode(basetemp)) > gate.BASETEMP_MAX_BYTES
    finally:
        shutil.rmtree(basetemp, ignore_errors=True)


def test_basetemp_limit_applies_only_on_posix(gate):
    assert gate.basetemp_limit_applies() is (os.name == "posix")


def test_main_reports_gate_error_for_overlong_basetemp_without_running_pytest(
        gate, tmp_path, monkeypatch, isolated_process_state, capsys):
    long_tmp = _use_long_tmpdir(monkeypatch, tmp_path)
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", ())
    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: True)
    monkeypatch.setattr(gate, "ensure_sw_core_from_worktree", lambda worktree: None)

    def boom(args):
        raise AssertionError("暫存路徑過長時不應執行 pytest")

    monkeypatch.setattr(pytest, "main", boom)
    assert gate.main([]) == gate.EXIT_GATE_ERROR
    assert "超過上限" in capsys.readouterr().err
    assert list(long_tmp.iterdir()) == []


def test_docs_state_the_basetemp_rule_and_revision(gate):
    """文件與常數一致：位置規則、長度上限、候選根與 revision 都要寫出來。"""
    text = (ROOT / "docs" / "thala-gate.md").read_text(encoding="utf-8")
    for root in gate.SHORT_TEMP_ROOTS:
        assert f"`{root}`" in text
    for token in ("SHORT_TEMP_ROOTS", "BASETEMP_MAX_BYTES", f"{gate.BASETEMP_MAX_BYTES} bytes", "sun_path"):
        assert token in text, token
    assert "revision" in text and "`revision` 已升為 2" in text


def test_sw_core_must_come_from_worktree(gate, tmp_path):
    gate.ensure_sw_core_from_worktree(ROOT)
    with pytest.raises(gate.GateError):
        gate.ensure_sw_core_from_worktree(tmp_path)


# ---- exit code：原樣沿用，5 視為失敗 ----

@pytest.mark.parametrize("code", [0, 1, 2, 3, 4])
def test_gate_exit_code_passes_pytest_code_through(gate, code):
    assert gate.gate_exit_code(code) == code


def test_exit_5_no_tests_collected_is_a_failure(gate, capsys):
    assert gate.gate_exit_code(5) != 0
    assert gate.gate_exit_code(pytest.ExitCode.NO_TESTS_COLLECTED) != 0
    assert "沒有收到任何測試" in capsys.readouterr().err


@pytest.fixture()
def isolated_process_state(monkeypatch):
    """main() 會改 cwd／sys.path／sys.dont_write_bytecode；測試結束要還原。"""
    monkeypatch.chdir(ROOT)
    monkeypatch.setattr(sys, "path", list(sys.path))
    monkeypatch.setattr(sys, "dont_write_bytecode", sys.dont_write_bytecode)
    monkeypatch.setenv("THALA_GATE_WORKTREE", str(ROOT))


def _fake_pytest_main(monkeypatch, code, captured):
    def main(args):
        captured.append(list(args))
        captured.append(Path(next(a for a in args if a.startswith("--basetemp=")).split("=", 1)[1]).is_dir())
        return code

    monkeypatch.setattr(pytest, "main", main)


@pytest.mark.parametrize("pytest_code, expected", [(0, 0), (1, 1), (5, 5)])
def test_main_returns_pytest_code_and_cleans_basetemp(gate, monkeypatch, isolated_process_state,
                                                      pytest_code, expected):
    captured: list = []
    _fake_pytest_main(monkeypatch, pytest.ExitCode(pytest_code), captured)
    monkeypatch.setattr(gate, "ensure_sw_core_from_worktree", lambda worktree: None)
    assert gate.main([]) == expected
    args, basetemp_existed = captured
    assert basetemp_existed is True
    basetemp = Path(next(a for a in args if a.startswith("--basetemp=")).split("=", 1)[1])
    assert not gate.is_within(basetemp, ROOT)
    assert not basetemp.exists()  # 結束後清除
    assert sys.path[0] == str(ROOT)
    assert Path.cwd() == ROOT


def test_main_exit_5_is_nonzero(gate, monkeypatch, isolated_process_state):
    captured: list = []
    _fake_pytest_main(monkeypatch, pytest.ExitCode.NO_TESTS_COLLECTED, captured)
    monkeypatch.setattr(gate, "ensure_sw_core_from_worktree", lambda worktree: None)
    assert gate.main([]) != 0


def test_main_rejects_extra_arguments_without_running_pytest(gate, monkeypatch, isolated_process_state):
    def boom(args):
        raise AssertionError("不應執行 pytest")

    monkeypatch.setattr(pytest, "main", boom)
    assert gate.main(["tests/test_wal.py"]) == gate.EXIT_GATE_ERROR


def test_main_runs_pytest_in_process_with_worktree_first_on_sys_path(gate, monkeypatch, isolated_process_state):
    seen: dict = {}

    def main(args):
        seen["sys_path0"] = sys.path[0]
        seen["same_process"] = os.getpid()
        return pytest.ExitCode.OK

    monkeypatch.setattr(pytest, "main", main)
    monkeypatch.setattr(gate, "ensure_sw_core_from_worktree", lambda worktree: None)
    assert gate.main([]) == 0
    assert seen == {"sys_path0": str(ROOT), "same_process": os.getpid()}


# ---- 入口以 __main__ 執行（模擬 bootstrap：sys.path[0] 為入口目錄，runpy 執行入口）----

GATE_MODULE = "serialwrap_thala_gate"


@contextlib.contextmanager
def _fresh_gate_import():
    """讓 runpy 執行 run.py 時重新匯入 gate 模組。

    在真正的 gate 行程裡，sys.modules 的 `serialwrap_thala_gate` 就是正在執行的 gate 模組，
    bootstrap 結束時會用它的 `__file__` 驗證 `package=serialwrap_thala_gate` 是否由 worktree 載入；
    因此離開時必須把原本的物件放回去，不能只是 pop。
    """
    saved = sys.modules.pop(GATE_MODULE, None)
    try:
        yield
    finally:
        if saved is None:
            sys.modules.pop(GATE_MODULE, None)
        else:
            sys.modules[GATE_MODULE] = saved


def test_run_py_exits_with_gate_result_via_runpy(definition, entry_dir, monkeypatch, isolated_process_state):
    monkeypatch.syspath_prepend(str(entry_dir))
    # 代表「gate 行程裡正在執行的 gate 模組」：測試前後都必須仍在 sys.modules 裡。
    running_gate_module = types.ModuleType(GATE_MODULE)
    monkeypatch.setitem(sys.modules, GATE_MODULE, running_gate_module)

    def fake_main(args):
        return pytest.ExitCode.NO_TESTS_COLLECTED

    monkeypatch.setattr(pytest, "main", fake_main)
    entry = str(ROOT / definition["how_to_execute"].split()[0])
    monkeypatch.setattr(sys, "argv", [entry])  # bootstrap 設 sys.argv = [entry] + 其餘參數（此 gate 無其餘參數）
    # sw_core 在本測試行程內已由 worktree 載入，ensure_sw_core_from_worktree 照常執行
    with _fresh_gate_import():
        with pytest.raises(SystemExit) as exc:
            runpy.run_path(entry, run_name="__main__")
    assert exc.value.code == 5
    assert sys.modules.get(GATE_MODULE) is running_gate_module


# ---- 必要依賴缺失不得被轉成 SKIP（第 2 輪 STAGE3-99b7a06-1）----


def test_changelog_fragments_requires_policy_engine_not_skip(monkeypatch):
    """`test_changelog_fragments.py` 缺少 policy engine 時必須在匯入階段失敗，不得整檔 skip。

    該檔列於 p7_gate／s21_gate 的凍結必要集合；缺必要依賴把「收集錯誤」轉成 `pytest.importorskip`
    的 skip，等於把 FAIL 改成 SKIP。本測試放在不匯入 policy_check 的檔案，才能在引擎缺席時照常執行。
    `importorskip` 丟出的 `Skipped` 不是 ImportError，必須明確攔下，否則 pytest 會把本測試也記成 SKIPPED。
    """
    for name in ("policy_check", "policy_check.changelog"):
        monkeypatch.setitem(sys.modules, name, None)  # None＝匯入視為失敗；子模組也要封，否則可能取到快取
    path = ROOT / "tests" / "test_changelog_fragments.py"
    spec = importlib.util.spec_from_file_location("_sw_changelog_fragments_engine_missing", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    try:
        spec.loader.exec_module(module)
    except pytest.skip.Exception:
        pytest.fail("缺少 policy engine 時 test_changelog_fragments.py 被轉成 skip；必要依賴缺失必須維持失敗")
    except ImportError:
        return  # 預期：收集階段 ImportError，pytest 會把整份收集記為 error（非零結束碼）
    pytest.fail("缺少 policy engine 時 test_changelog_fragments.py 竟然匯入成功")
