"""re2 輪縮成「相關測試」的守門（scripts/ci/re2_scope.py）。

前提：google-re2 只影響 `sw_core/event_engine/schema.py::_re2_compile` 一個接縫，而且只有載入事件規則時會走到：
建立比對器時每條規則一次（`contains` 也以跳脫後的字面量編譯），驗證 `regex` 規則時再一次。
本檔釘住這個前提（產品碼出現第二個接縫就失敗），並驗證相關檔案是由原始碼算出來的，不是手寫名單。
另一道守門在 CI：無 re2 的整套測試在行程內實測誰呼叫了接縫，名單外的檔案碰到就讓匯總失敗（見 tests/test_ci_shards.py）。
"""
from __future__ import annotations

import ast
import re
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable]

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.ci import re2_scope  # noqa: E402

SEAM_FILES = {"sw_core/event_engine/matcher.py", "sw_core/event_engine/schema.py"}


@pytest.fixture(scope="module")
def related() -> dict[str, str]:
    return re2_scope.related_test_files(ROOT)


# ---------------------------------------------------------------- 1. 前提：產品碼只有一個接縫


@pytest.mark.memory_only
def test_product_code_has_a_single_re2_seam():
    """sw_core 內提到 re2 或規則種類的只有 schema／matcher（也沒有隨附預設規則）；`import re2` 只有一處，呼叫 `_re2_compile` 只有兩處。"""
    word = re.compile(r"(?<![A-Za-z0-9])_?re2(?![A-Za-z0-9])|[\"'](?:regex|contains)[\"']|\bkind\W{1,4}(?:regex|contains)\b")
    mentions = {
        p.relative_to(ROOT).as_posix() for p in (ROOT / "sw_core").rglob("*")
        if p.is_file() and p.suffix in {".py", ".yaml", ".yml", ".json", ".toml"} and word.search(p.read_text(encoding="utf-8"))
    }
    assert mentions == SEAM_FILES, f"re2 接縫不再只有一處，re2 輪的縮減前提不成立：{sorted(mentions ^ SEAM_FILES)}"

    imports, calls = [], []
    for relative in sorted(SEAM_FILES):
        for node in ast.walk(ast.parse((ROOT / relative).read_text(encoding="utf-8"))):
            if isinstance(node, ast.Import) and any(alias.name == "re2" for alias in node.names):
                imports.append(relative)
            if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == "_re2":
                calls.append((relative, "_re2." + node.attr))
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "_re2_compile":
                calls.append((relative, "_re2_compile"))
    assert imports == ["sw_core/event_engine/schema.py"]
    assert sorted(calls) == [
        ("sw_core/event_engine/matcher.py", "_re2_compile"),
        ("sw_core/event_engine/schema.py", "_re2.compile"),
        ("sw_core/event_engine/schema.py", "_re2_compile"),
    ]


@pytest.mark.process_rpc
def test_seam_is_reached_when_a_rule_is_loaded():
    """在乾淨行程以探針取代 `_re2_compile`：兩種規則建立比對器時都呼叫一次，驗證規則時只有 regex 呼叫；匯入模組本身不呼叫。"""
    script = '''
import sw_core.event_engine.schema as schema
import sw_core.event_engine.matcher as matcher
calls = []
original = schema._re2_compile
def probe(value, flags):
    calls.append(value)
    return original(value, flags)
schema._re2_compile = matcher._re2_compile = probe
print("import", len(calls))
for kind in ("contains", "regex"):
    matcher.PatternMatcher(schema.Pattern(kind=kind, value="boot", flags=""))
    print(kind, "matcher", len(calls))
    calls.clear()
    schema.validate_rule_dict({"schema_version": 1, "owner": "o", "name": "n", "kind": "tool", "selectors": ["COM0"],
                               "pattern": {"kind": kind, "value": "boot"}, "handler": {"exec": ["true"]}})
    print(kind, "schema", len(calls))
    calls.clear()
'''
    run = subprocess.run([sys.executable, "-c", script], cwd=ROOT, capture_output=True, text=True, timeout=60)
    assert run.returncode == 0, run.stderr
    assert run.stdout.splitlines() == [
        "import 0", "contains matcher 1", "contains schema 0", "regex matcher 1", "regex schema 1"]


# ---------------------------------------------------------------- 2. 相關檔案由原始碼算出


@pytest.mark.memory_only
def test_repo_scope_contains_every_known_re2_sensitive_file(related):
    """有 re2／無 re2 結果不同的五支測試所在檔（hosted 兩輪逐支比對）與事件引擎的主要測試都必須在內。"""
    expected = {
        "tests/contract_blackbox/test_bb_daemon_e2e.py",
        "tests/contract_blackbox/test_p7_events.py",
        "tests/contract_blackbox/test_p7_latency_noise.py",
        "tests/test_concurrency_races.py",
        "tests/test_p7_goldens_fresh.py",
        "tests/test_event_engine.py",
        "tests/test_event_matcher.py",
        "tests/test_event_rpc.py",
        "tests/test_event_schema.py",
    }
    assert expected <= set(related), sorted(expected - set(related))


@pytest.mark.memory_only
def test_repo_scope_contains_every_file_that_imports_re2_or_the_engine(related):
    """以另一種簡單寫法（逐行比對原文）交叉核對：直接匯入 re2、事件引擎，或寫出事件規則的測試檔都在內。"""
    needle = re.compile(
        r"^\s*(?:import re2\b|from sw_core\.event_engine|import sw_core\.event_engine|from sw_core import event_engine)"
        r"|importorskip\(\s*[\"']re2[\"']|[\"']kind[\"']\s*:\s*[\"'](?:contains|regex)[\"']|kind=[\"'](?:contains|regex)[\"']", re.MULTILINE)
    direct = {
        p.relative_to(ROOT).as_posix() for p in (ROOT / "tests").rglob("test_*.py")
        if needle.search(p.read_text(encoding="utf-8"))
    }
    assert direct and direct <= set(related), sorted(direct - set(related))


CASES = {
    "import-re2": ("import re2\n", {}),
    "lazy-import": ("def test_x():\n    import re2\n", {}),
    "importorskip": ("import pytest\n\ndef test_x():\n    pytest.importorskip('re2')\n", {}),
    "subprocess-probe": ("CMD = ['python3', '-c', 'import re2']\n", {}),
    "engine": ("from sw_core.event_engine import EventEngine\n", {}),
    "engine-from-package": ("from sw_core import event_engine\n", {}),
    "engine-by-name": ("import importlib\nM = importlib.import_module('sw_core.event_engine.schema')\n", {}),
    "rule-dict": ("RULE = {'pattern': {'kind': 'regex', 'value': 'x'}}\n", {}),
    "rule-dict-contains": ("RULE = {'pattern': {'kind': 'contains', 'value': 'x'}}\n", {}),
    "rule-keyword": ("def test_x():\n    Pattern(kind='contains', value='x')\n", {}),
    "rule-assigned": ("def test_x(rule):\n    rule['pattern']['kind'] = 'regex'\n", {}),
    "rule-parametrized": ("KINDS = ('contains', 'regex')\n\ndef rule(kind):\n    return {'kind': kind, 'value': 'x'}\n", {}),
    "rule-json": ("RULE = '{\"pattern\": {\"kind\": \"regex\"}}'\n", {}),
    "rule-yaml": ("RULE = 'pattern:\\n  kind: regex\\n'\n", {}),
    "rule-fstring": ("K = 1\nRULE = f'kind: regex {K}'\n", {}),
    "helper": ("import helper_rules\n", {"tests/helper_rules.py": "RULE = {'kind': 'regex'}\n"}),
    "helper-of-helper": ("from helper_a import x\n", {
        "tests/helper_a.py": "import helper_b\nx = 1\n", "tests/helper_b.py": "from sw_core.event_engine import schema\n"}),
    "script-by-path": ("P = 'scripts/rust/capture_rules.py'\n", {"scripts/rust/capture_rules.py": "import re2\n"}),
    "script-by-import": ("def test_x():\n    import capture_rules\n", {"scripts/rust/capture_rules.py": "K = {'kind': 'regex'}\n"}),
    "script-of-script": ("P = 'outer.py'\n", {
        "scripts/outer.py": "import inner\n", "scripts/inner.py": "from sw_core.event_engine import schema\n"}),
    "data-file": ("P = ROOT / 'golden' / 'rules.ndjson'\n", {"contracts/golden/rules.ndjson": '{"kind": "regex"}\n'}),
    "func-test-case": ("CASE = 'ev-01'\n", {"func-test/cases/ev-01.yaml": "pattern: {kind: contains, value: boot}\n"}),
    "data-stem": ("NAMES = ['rules']\n", {"contracts/golden/rules.ndjson": '{"rule": "{\\"kind\\": \\"regex\\"}"}\n'}),
    "conftest": ("def test_x():\n    pass\n", {"tests/sub/conftest.py": "RULE = {'kind': 'regex'}\n"}),
}


def _tree(tmp_path: Path, test_source: str, others: dict[str, str]) -> Path:
    files = {"tests/sub/test_case.py": test_source, "tests/test_plain.py": "def test_ok():\n    pass\n", **others}
    for name, text in files.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return tmp_path


@pytest.mark.memory_only
@pytest.mark.parametrize("case", sorted(CASES))
def test_new_related_test_is_picked_up_without_a_hand_written_list(tmp_path, case):
    source, others = CASES[case]
    assert set(re2_scope.related_test_files(_tree(tmp_path, source, others))) == {"tests/sub/test_case.py"}


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "source",
    [
        '"""說明文字提到 re2 與 kind: regex，不是程式。"""\n',
        "# import re2\nX = 1\n",
        "PROMPT = {'prompt_regex': 'x'}\n",
        "X = 'store2 re2x core2'\n",
        "RULE = {'kind': 'tool', 'value': 'x'}\nCHECK = 'contains'\n",
        "def row(kind):\n    return {'kind': kind, 'value': 1}\n",
    ],
    ids=["docstring", "comment", "other-regex", "substring", "other-kind", "unrelated-kind-variable"],
)
def test_mentions_that_cannot_reach_the_seam_do_not_widen_the_scope(tmp_path, source):
    assert re2_scope.related_test_files(_tree(tmp_path, source, {})) == {}


@pytest.mark.memory_only
def test_scope_fails_closed_on_unreadable_source(tmp_path):
    root = _tree(tmp_path, "def broken(:\n", {})
    with pytest.raises(re2_scope.ScopeError, match="test_case.py"):
        re2_scope.related_test_files(root)
    with pytest.raises(re2_scope.ScopeError):
        re2_scope.related_test_files(tmp_path / "no-such-repo")
