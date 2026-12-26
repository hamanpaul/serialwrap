"""pytest 外掛：收集整套測試、只執行自己那一批，並寫出供匯總核對的報告（分批與核對規則見 shard_tests.py）。

以 `-p scripts.ci.pytest_shard --ci-shard <第幾批>/<共幾批> --ci-shard-env <環境> --ci-shard-out <目錄>` 啟用；沒有 `--ci-shard` 時完全不動作。
設定一律走命令列、不走環境變數：測試本身會再起子行程跑 pytest，環境變數會被繼承，命令列不會。

- 每一批都收集整套 `tests/`，各自算出同一份分批，因此不需要先跑一個「收集」job，匯總也能逐批比對收集結果。
- 選取發生在其他收集 hook（`-m`、`--deselect`、conftest）全部跑完之後。
- 報告在 session 完全結束後才寫（含 conftest live guard 改過的結束碼）；行程中途死掉就沒有報告，匯總會判失敗。
- 無 re2 的整套測試另以 `sys.monitoring` 記下行程內哪些測試呼叫了 re2 接縫（只監看那一個函式），供核對 re2 輪的範圍。
"""
from __future__ import annotations

import json
import sys
from importlib.util import find_spec
from pathlib import Path
from typing import Any

import pytest

from scripts.ci import shard_tests

PLUGIN_NAME = "sw_ci_shard"
_MONITOR_NAME = "sw-ci-re2-scope"
_SEAM_MODULES = ("sw_core.event_engine.schema",)
_SEAM_FUNCTION = "_re2_compile"


def pytest_addoption(parser: pytest.Parser) -> None:
    group = parser.getgroup("ci-shard", "CI 測試分批")
    group.addoption("--ci-shard", metavar="I/N", help="執行第 I 批（共 N 批）")
    group.addoption("--ci-shard-env", metavar="NAME", help="權重檔的環境名稱（linux／windows）")
    group.addoption("--ci-shard-scope", choices=("all", "re2"), default="all", help="re2：只選可能受 google-re2 影響的測試檔")
    group.addoption("--ci-shard-weights", metavar="PATH", default=str(shard_tests.DEFAULT_WEIGHTS))
    group.addoption("--ci-shard-out", metavar="DIR", help="報告輸出目錄（寫入 shard.json）")


def pytest_configure(config: pytest.Config) -> None:
    raw = config.getoption("--ci-shard")
    if raw is None:
        return
    config.pluginmanager.register(ShardPlugin(config, raw), PLUGIN_NAME)


def _parse(raw: str) -> tuple[int, int]:
    index, slash, count = raw.partition("/")
    if not (slash and index.isdecimal() and count.isdecimal() and 1 <= int(index) <= int(count)):
        raise pytest.UsageError(f"--ci-shard 必須是 I/N 且 1 ≤ I ≤ N：{raw!r}")
    return int(index), int(count)


class _SeamMonitor:
    """監看 `_re2_compile` 的呼叫；只對該函式的 code object 設事件，不影響其他程式碼。"""

    def __init__(self) -> None:
        self.called = False
        self._watched: list[Any] = []
        self._monitoring = getattr(sys, "monitoring", None)
        self._tool: int | None = None
        if self._monitoring is not None:
            # 由高號往低號挑：測試本身由 0 號起找可用工具 ID。
            self._tool = next((i for i in range(5, -1, -1) if self._monitoring.get_tool(i) is None), None)
        if self._tool is not None:
            self._monitoring.use_tool_id(self._tool, _MONITOR_NAME)
            self._monitoring.register_callback(self._tool, self._monitoring.events.PY_START, self._on_start)

    def _on_start(self, _code: Any, _offset: int) -> None:
        self.called = True

    def attach(self) -> None:
        """模組第一次匯入（或被重新載入）後把監看掛上去。"""
        if self._tool is None:
            return
        for name in _SEAM_MODULES:
            code = getattr(getattr(sys.modules.get(name), _SEAM_FUNCTION, None), "__code__", None)
            if code is not None and not any(code is seen for seen in self._watched):
                self._monitoring.set_local_events(self._tool, code, self._monitoring.events.PY_START)
                self._watched.append(code)

    def close(self) -> None:
        if self._tool is not None:
            for code in self._watched:
                self._monitoring.set_local_events(self._tool, code, 0)
            self._monitoring.free_tool_id(self._tool)
            self._tool = None


class ShardPlugin:
    def __init__(self, config: pytest.Config, raw: str) -> None:
        self.index, self.count = _parse(raw)
        self.env = config.getoption("--ci-shard-env")
        self.scope = config.getoption("--ci-shard-scope")
        out = config.getoption("--ci-shard-out")
        if not self.env or not out:
            raise pytest.UsageError("--ci-shard 必須同時給 --ci-shard-env 與 --ci-shard-out")
        self.path = Path(out) / shard_tests.REPORT_NAME
        # 先移除上一次的報告：本次若被拒絕或中途死掉，不得讓舊報告冒充結果。
        self.path.unlink(missing_ok=True)
        try:
            self.weights = shard_tests.load_weights(Path(config.getoption("--ci-shard-weights")), self.env)
        except shard_tests.ShardError as exc:
            raise pytest.UsageError(str(exc)) from exc
        self.root = config.rootpath
        self.commit = shard_tests.git_head(self.root)
        self.re2_installed = find_spec("re2") is not None
        self.planned = False
        self.selecting = False
        self.full: list[str] = []
        self.selected: list[str] = []
        self.assigned: list[str] = []
        self.excluded: list[str] = []
        self.collect_errors: list[dict[str, str]] = []
        self.collect_skips: list[dict[str, str]] = []
        self.results: list[dict[str, Any]] = []
        self.current: dict[str, Any] | None = None
        self.touched: list[str] = []
        self.monitor = _SeamMonitor()

    # ---- 收集與選取 ----

    def pytest_collectreport(self, report: pytest.CollectReport) -> None:
        if report.failed:
            self.collect_errors.append({"nodeid": report.nodeid, "message": str(report.longrepr)[-2000:]})
        elif report.skipped:
            longrepr = report.longrepr
            if isinstance(longrepr, tuple) and len(longrepr) >= 3:
                reason = str(longrepr[2]).strip()
            else:
                reason = str(longrepr or "").strip()
            self.collect_skips.append({
                "nodeid": report.nodeid.replace("\\", "/"),
                "reason": (reason or "collection skipped")[-2000:],
            })

    def pytest_deselected(self, items: list[pytest.Item]) -> None:
        if not self.selecting:
            self.excluded.extend(item.nodeid for item in items)

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_collection_modifyitems(self, session: pytest.Session, config: pytest.Config, items: list[pytest.Item]):
        result = yield
        self.full = [item.nodeid for item in items]
        try:
            files = self._related_files() if self.scope == "re2" else None
            self.selected = [n for n in self.full if files is None or shard_tests.nodeid_file(n) in files]
            self.assigned = shard_tests.build_plan(self.selected, self.weights, self.count).shards[self.index - 1]
        except ValueError as exc:
            if self.collect_errors:
                # 收集階段已有錯誤：pytest 會以結束碼 2 中止；仍寫報告，讓匯總指出是哪個檔案。
                self.planned = True
                return result
            raise pytest.UsageError(str(exc)) from exc
        self.planned = True
        mine = set(self.assigned)
        rest = [item for item in items if item.nodeid not in mine]
        items[:] = [item for item in items if item.nodeid in mine]
        self.selecting = True
        try:
            if rest:
                config.hook.pytest_deselected(items=rest)
        finally:
            self.selecting = False
        return result

    def _related_files(self) -> set[str]:
        from scripts.ci import re2_scope

        return set(re2_scope.related_test_files(self.root))

    # ---- 執行紀錄：每次 logstart～logfinish 記一列，同一支跑兩次就會有兩列 ----

    def pytest_runtest_logstart(self, nodeid: str) -> None:
        self.monitor.attach()
        self.monitor.called = False
        self.current = {"nodeid": nodeid, "outcome": "none", "duration": 0.0}

    def pytest_runtest_logreport(self, report: pytest.TestReport) -> None:
        row = self.current
        if row is None or row["nodeid"] != report.nodeid:
            return
        # 子測試（pytest 9 subtests）的時間已算在父測試的 call 內，只看成敗。
        subtest = getattr(report, "context", None) is not None
        if not subtest:
            row["duration"] += report.duration
        if report.failed:
            row["outcome"] = "failed"
        elif row["outcome"] == "failed" or subtest:
            pass
        elif hasattr(report, "wasxfail"):
            row["outcome"] = "xfailed" if report.skipped else "xpassed"
        elif report.skipped:
            row["outcome"] = "skipped"
        elif report.when == "call":
            row["outcome"] = "passed"

    def pytest_runtest_logfinish(self, nodeid: str) -> None:
        row, self.current = self.current, None
        if row is not None and row["nodeid"] == nodeid:
            row["duration"] = round(row["duration"], 4)
            self.results.append(row)
            # 模組可能在本支測試中才第一次匯入：該次呼叫量不到，由靜態判定涵蓋；此後都量得到。
            if self.monitor.called:
                self.touched.append(nodeid)

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_sessionfinish(self, session: pytest.Session):
        try:
            return (yield)
        finally:
            self.monitor.close()
            if self.planned:
                self._write(int(session.exitstatus))

    def _write(self, exit_status: int) -> None:
        report = {
            "schema": shard_tests.REPORT_SCHEMA,
            "env": self.env,
            "scope": self.scope,
            "index": self.index,
            "count": self.count,
            "commit": self.commit,
            "python": sys.version.split()[0],
            "re2_installed": self.re2_installed,
            "finished": True,
            "exit_status": exit_status,
            "collect_errors": self.collect_errors,
            "collect_skips": self.collect_skips,
            "excluded": self.excluded,
            "full": self.full,
            "selected": self.selected,
            "assigned": self.assigned,
            "results": self.results,
            "re2_touched": self.touched,
        }
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text(json.dumps(report, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
