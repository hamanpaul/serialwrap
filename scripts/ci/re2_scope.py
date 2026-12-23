"""由原始碼算出「可能走到 google-re2」的測試檔（re2 輪只跑這些；不維護手寫名單）。

依據：google-re2 是可選依賴，產品碼只有 `sw_core/event_engine/schema.py::_re2_compile` 一個接縫，而且只有「載入一條事件規則」
（驗證規則或建立比對器）會走到（`tests/test_ci_re2_scope.py` 釘住這個前提）。規則的 `pattern.kind` 是必填欄位，只能是
`contains` 或 `regex`。因此一支測試的結果要受「有沒有裝 re2」影響，它自己或它用到的輔助程式、資料檔必須：匯入／探測 re2、
匯入事件引擎，或寫出這兩種 `kind` 之一的規則——不論規則是在行程內使用，還是經 CLI／RPC／檔案交給另一個 daemon 行程。

判定（寧可多列；docstring 與註解不算）：

- 直接：測試檔的 import 或字串常數提到 `re2`、`event_engine`，或寫出事件規則。
- 輔助模組：測試檔（遞移）匯入的 `tests/` 輔助檔符合上述條件；`conftest.py` 符合時，同目錄以下全部測試都算。
- 腳本與工具：`scripts/`、`tools/` 等 Python 檔（遞移）匯入 re2／事件引擎或寫出事件規則時，提到該檔名的測試。
- 資料：`contracts/`、`func-test/` 等資料檔含事件規則時，提到該檔名的測試。`tests/acceptance/` 是驗收條文與鎖，不是規則資料，不列入。

無法解析的原始碼一律報錯（fail-closed）。只用標準函式庫，不 import sw_core。
"""
from __future__ import annotations

import ast
import re
from collections.abc import Iterable, Mapping
from pathlib import Path, PurePosixPath

PYTHON_ROOTS = ("tests", "scripts", "tools", "realhw", "reliability", "regression", "func-test")
DATA_ROOTS = ("contracts", *PYTHON_ROOTS)
DATA_SUFFIXES = {".json", ".ndjson", ".jsonl", ".yaml", ".yml", ".toml", ".txt"}
DATA_EXCLUDED = ("tests/acceptance/",)

ENGINE = "event_engine"
_RE2 = re.compile(r"(?<![A-Za-z0-9])_?re2(?![A-Za-z0-9])")
RULE_KINDS = frozenset({"contains", "regex"})
# 字串或資料檔裡的規則：JSON／YAML／關鍵字引數寫法，容許字串內再跳脫一層引號（ndjson 內嵌 JSON）。
_RULE_TEXT = re.compile(r"\bkind[\\\"']*\s*[:=]\s*[\\\"']*(?:contains|regex)\b")


class ScopeError(ValueError):
    """無法可靠算出範圍。"""


def _constant(node: ast.AST | None) -> object:
    return node.value if isinstance(node, ast.Constant) else None


def _writes_rule(node: ast.AST, *, indirect: bool) -> bool:
    """以 Python 語法寫出的規則 pattern：`{"kind": "contains", ...}`、`kind="regex"`、`x["kind"] = "regex"`。

    `indirect`：`kind` 由變數帶入（例如 parametrize）時，以 pattern 的另一個必填鍵 `value` 辨認；只在同檔另有規則種類的字串時採用。
    """
    if isinstance(node, ast.Assign):
        return _constant(node.value) in RULE_KINDS and any(
            isinstance(target, ast.Subscript) and _constant(target.slice) == "kind" for target in node.targets)
    if isinstance(node, ast.Dict):
        fields = {_constant(key): value for key, value in zip(node.keys, node.values)}
    elif isinstance(node, ast.Call):
        fields = {keyword.arg: keyword.value for keyword in node.keywords}
    else:
        return False
    kind = fields.get("kind")
    if isinstance(kind, ast.Constant):
        return kind.value in RULE_KINDS
    return kind is not None and indirect and "value" in fields


class _Source:
    """一個 Python 檔的 import 名稱與字串常數（不含 docstring）。"""

    def __init__(self, relative: str, text: str) -> None:
        self.relative = relative
        try:
            tree = ast.parse(text, filename=relative)
        except (SyntaxError, ValueError) as exc:
            raise ScopeError(f"無法解析 {relative}：{exc}") from exc
        docstrings = {
            id(node.body[0].value)
            for node in ast.walk(tree)
            if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))
            and node.body and isinstance(node.body[0], ast.Expr) and isinstance(node.body[0].value, ast.Constant)
        }
        self.imports: set[str] = set()
        self.strings: set[str] = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                self.imports.update(alias.name for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                module = node.module or ""
                self.imports.add(module)
                self.imports.update(f"{module}.{alias.name}".lstrip(".") for alias in node.names)
            elif isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in docstrings:
                self.strings.add(node.value)

        indirect = bool(self.strings & RULE_KINDS)
        self.has_rule = any(_writes_rule(node, indirect=indirect) for node in ast.walk(tree))

    @property
    def import_parts(self) -> set[str]:
        return {part for name in self.imports for part in name.split(".") if part}

    def executes_seam(self) -> str | None:
        """匯入 re2／事件引擎，或寫出事件規則（只提到名稱不算）。"""
        parts = self.import_parts
        if "re2" in parts:
            return "import re2"
        if ENGINE in parts:
            return f"import {ENGINE}"
        if self.has_rule or any(_RULE_TEXT.search(s) for s in self.strings):
            return "事件規則"
        return None

    def mentions_seam(self) -> str | None:
        reason = self.executes_seam()
        if reason is not None:
            return reason
        if any(_RE2.search(s) for s in self.strings):
            return "字串提到 re2"
        if any(ENGINE in s for s in self.strings):
            return f"字串提到 {ENGINE}"
        return None


def _python_sources(repo: Path) -> dict[str, _Source]:
    sources: dict[str, _Source] = {}
    for top in PYTHON_ROOTS:
        for path in sorted((repo / top).rglob("*.py")):
            relative = path.relative_to(repo).as_posix()
            try:
                text = path.read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError) as exc:
                raise ScopeError(f"無法讀取 {relative}：{exc}") from exc
            sources[relative] = _Source(relative, text)
    return sources


def _rule_data_files(repo: Path) -> set[str]:
    found: set[str] = set()
    for top in DATA_ROOTS:
        for path in sorted((repo / top).rglob("*")):
            relative = path.relative_to(repo).as_posix()
            if path.suffix not in DATA_SUFFIXES or relative.startswith(DATA_EXCLUDED) or not path.is_file():
                continue
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError as exc:
                raise ScopeError(f"無法讀取 {relative}：{exc}") from exc
            if _RULE_TEXT.search(text):
                found.add(relative)
    return found


def _spread(seeds: Mapping[str, str], sources: Mapping[str, _Source]) -> dict[str, str]:
    """沿 import 遞移：匯入帶標記模組（以檔名比對）的檔案也帶標記。"""
    marked = dict(seeds)
    parts = {name: source.import_parts for name, source in sources.items()}
    changed = True
    while changed:
        changed = False
        stems = {PurePosixPath(name).stem: name for name in marked if PurePosixPath(name).stem not in {"__init__", "__main__", "conftest"}}
        for name in sources:
            if name in marked:
                continue
            hit = next((stem for stem in sorted(stems) if stem in parts[name]), None)
            if hit is not None:
                marked[name] = f"匯入 {stems[hit]}（{marked[stems[hit]]}）"
                changed = True
    return marked


def _mentions(source: _Source, names: Iterable[str]) -> str | None:
    """字串或 import 提到某個檔：整個字串就是主檔名，或字串裡有它的檔名；Python 檔另認點分模組路徑。"""
    for name in names:
        path = PurePosixPath(name)
        if path.stem in source.import_parts:
            return name
        file_name = re.compile(rf"(?<![A-Za-z0-9_]){re.escape(path.name)}(?![A-Za-z0-9_])")
        module = re.compile(rf"\.{re.escape(path.stem)}(?![A-Za-z0-9_])") if path.suffix == ".py" else None
        for text in source.strings:
            if text == path.stem or file_name.search(text) or (module is not None and module.search(text)):
                return name
    return None


def related_test_files(repo: Path) -> dict[str, str]:
    """回傳 `{測試檔相對路徑: 列入原因}`。"""
    repo = Path(repo)
    if not (repo / "tests").is_dir():
        raise ScopeError(f"{repo} 沒有 tests/")
    sources = _python_sources(repo)
    in_tests = {name: source for name, source in sources.items() if name.startswith("tests/")}
    outside = {name: source for name, source in sources.items() if name not in in_tests}

    script_seeds = {name: reason for name, source in outside.items() if (reason := source.executes_seam())}
    carriers = sorted(_spread(script_seeds, outside)) + sorted(_rule_data_files(repo))

    seeds: dict[str, str] = {}
    for name, source in in_tests.items():
        reason = source.mentions_seam()
        if reason is None:
            carrier = _mentions(source, carriers)
            reason = f"用到 {carrier}" if carrier else None
        if reason is not None:
            seeds[name] = reason
    marked = _spread(seeds, in_tests)

    related: dict[str, str] = {}
    conftest_dirs = {str(PurePosixPath(n).parent): n for n in marked if PurePosixPath(n).name == "conftest.py"}
    for name in in_tests:
        path = PurePosixPath(name)
        if not path.name.startswith("test_"):
            continue
        if name in marked:
            related[name] = marked[name]
            continue
        owner = next((conftest_dirs[str(p)] for p in path.parents if str(p) in conftest_dirs), None)
        if owner is not None:
            related[name] = f"{owner}（{marked[owner]}）"
    return dict(sorted(related.items()))


if __name__ == "__main__":
    for _name, _reason in related_test_files(Path(__file__).resolve().parents[2]).items():
        print(f"{_name}\t{_reason}")
