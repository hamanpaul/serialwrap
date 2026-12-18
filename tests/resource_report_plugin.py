"""pytest 資源報告外掛：報告 hook 的唯一宿主（P2-T13，TST-D-4、R5-F3、R5-F4）。

- `SW_RESOURCE_REPORT=<path>` 時於 `pytest_sessionfinish`（trylast，P0 live-guard 之後）寫出
  `l1-results.v1` 報告（`schema_version` 2）；報告同時是 L1 判定的輸入（見 tests/acceptance/l1_judge.py）。
- `core_portable` 項目若帶平台條件 SKIP，session exit status 升為 1（§11.2）；此閘門與是否寫報告無關。
- `SERIALWRAP_CLI_EXE` 有值時量測 `deployed_content`（start／end，R5-F4）。
- Stage 3 5B-2：設了 `SW_STAGE3_RUN_CONTEXT` 就驗證（不論有沒有 `SW_RESOURCE_REPORT`），通過時報告多一個
  `stage3_context: {sha256, context}`；不合法 → 結束碼 2、不執行案例、不寫報告（舊報告已先刪除）。
  設了 `SW_STAGE3_CLI_LOG` 而檔案已存在 → 結束碼 2（重來不接續）；sessionfinish flush CLI 觀測寫入端，
  零呼叫時建立 0 位元組檔。未設這兩個 env 時行為不變。
- Stage 3 N1a：設了 `SW_STAGE3_INSTANCE_ROOTS=<path>` 時，sessionfinish 把 `--basetemp`（label `basetemp`）與
  黑箱 helper 經 `bb_harness.register_instance_root` 登記的暫存根（label `<種類>-<序號>`）寫成
  `stage3-instance-roots.v1`；寫入失敗使結束碼非 0。未設時完全不動作。巢狀 pytest（例如 `bb_l15` 的 pid namespace
  子行程會繼承 env）只有最外層寫目標檔：外層 sessionstart 以 `SW_STAGE3_INSTANCE_ROOTS_PARTS` 宣告一個暫存目錄，
  子 session 各佔一個 part 檔寫入自己的根，外層結束時按啟動順序合併後移除目錄。

只 import stdlib、`tests/resource_report.py` 與 `realhw/deployed_content.py`（皆以路徑載入），
不得 import `sw_core` 或 root conftest。可由 root conftest 或任何 conftest（如 P3 黑箱）以
`config.pluginmanager.register(<本模組>, "sw_resource_report")` 註冊；同名只註冊一次。
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping
from typing import Any

import pytest

_HERE = pathlib.Path(__file__).resolve().parent
REPORT_ENV = "SW_RESOURCE_REPORT"
CLI_ENV = "SERIALWRAP_CLI_EXE"
DAEMON_ENV = "SERIALWRAP_DAEMON_EXE"
PLUGIN_NAME = "sw_resource_report"
CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
CLI_LOG_ENV = "SW_STAGE3_CLI_LOG"
# tests/contract_blackbox/cli_observations.py 以此固定名稱登記寫入端（bb_harness 載入）；plugin 不主動 import 它。
CLI_OBSERVATIONS_MODULE = "sw_stage3_cli_observations"
ROOTS_ENV = "SW_STAGE3_INSTANCE_ROOTS"
# tests/contract_blackbox/instance_roots.py 以此固定名稱登記登記表（bb_harness 載入）；plugin 不主動 import 它。
INSTANCE_ROOTS_MODULE = "sw_stage3_instance_roots"
INSTANCE_ROOTS_SCHEMA = "stage3-instance-roots.v1"
# 巢狀 pytest 的 part 檔目錄：最外層 session 於 sessionstart 建立並寫入 env，子行程繼承後視為 child，絕不寫目標檔。
ROOTS_PARTS_ENV = "SW_STAGE3_INSTANCE_ROOTS_PARTS"
_ROOTS_PARTS_MARKER = "owner"
_ROOTS_PART_NAME = re.compile(r"[0-9]{4}\.json")
_ROOT_LABEL_COUNTED = re.compile(r"([a-z][a-z0-9_]{0,24})-([0-9]+)")
_ROOT_LABEL_VALID = re.compile(r"[a-z][a-z0-9_-]{0,31}")
FORMAT = "l1-results.v1"
SCHEMA_VERSION = 2

# P1 T01 的能力式自動 SKIP（conftest 的 pytest_collection_modifyitems 設定），供 skip_kind 判定。
CAPABILITY_SKIP = pytest.StashKey[bool]()


def _load_shared(module_name: str, path: pathlib.Path) -> Any:
    """以路徑載入並登記到 sys.modules，確保同一行程只有一份模組狀態（例：`_FORCE_OS`）。"""
    existing = sys.modules.get(module_name)
    if existing is not None:
        return existing
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[module_name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(module_name, None)
        raise
    return module


rr = _load_shared("tests.resource_report", _HERE / "resource_report.py")

_ENV_SNAPSHOT: dict[str, str | None] | None = None
_state: dict[str, Any] = {}


def _reset() -> None:
    _state.clear()
    _state.update(
        collected=[],
        deselected=[],
        not_collected=[],
        rows=[],
        pending={},
        meta={},
        report_path=None,
        deployed_start=None,
        windows_git_start=None,
        stage3_context=None,
    )


_reset()


def capture_deployed_env(env: Mapping[str, str]) -> None:
    """root conftest 在清除 env 隔離前呼叫，保留 `SERIALWRAP_CLI_EXE`／`SERIALWRAP_DAEMON_EXE`（R5-F4）。"""
    global _ENV_SNAPSHOT
    _ENV_SNAPSHOT = {CLI_ENV: env.get(CLI_ENV), DAEMON_ENV: env.get(DAEMON_ENV)}


def _report_output_paths(config: pytest.Config, report_path: str) -> list[pathlib.Path]:
    paths = [pathlib.Path(report_path)]
    for name in ("xmlpath", "junitxml"):
        raw = getattr(config.option, name, None)
        if raw:
            paths.append(pathlib.Path(raw))
    return paths


def _windows_git_snapshot(root: pathlib.Path, output_paths: list[pathlib.Path]) -> dict[str, Any]:
    """取得 pytest 執行前後的 Git HEAD 與乾淨狀態，排除本次輸出的 L1／JUnit 檔。"""
    root = pathlib.Path(root).resolve()
    try:
        head = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True,
                              text=True, check=True, timeout=10).stdout.strip()
        status_argv = ["git", "-C", str(root), "status", "--porcelain", "--untracked-files=all", "--", "."]
        for output in output_paths:
            try:
                relative = output.resolve().relative_to(root).as_posix()
            except (OSError, ValueError):
                continue
            status_argv.append(f":(exclude){relative}")
        status = subprocess.run(status_argv, capture_output=True, text=True, check=True, timeout=10)
    except (OSError, subprocess.SubprocessError):
        return {"head": None, "clean": False}
    return {"head": head or None, "clean": bool(head) and not status.stdout.strip()}


def _env(name: str) -> str | None:
    if _ENV_SNAPSHOT is not None and name in _ENV_SNAPSHOT:
        return _ENV_SNAPSHOT[name]
    return os.environ.get(name)


def _deployed_module() -> Any:
    return _load_shared("realhw.deployed_content", _HERE.parent / "realhw" / "deployed_content.py")


_DIGEST_KEYS = (
    "cli_sha256",
    "release_manifest_sha256",
    "bundle_tree_sha256",
    "runtime_tree_sha256",
    "entry_dir_sha256",
    "daemon_sha256",
)


def _measure_deployed() -> dict[str, Any] | None:
    cli = _env(CLI_ENV)
    if not cli:
        return None
    dc = _deployed_module()
    daemon = _env(DAEMON_ENV)
    if not daemon:
        # 黑箱會退回 repo 內的 Python daemon；未設 daemon 即無法證明受測內容，digest 一律不輸出。
        measured = dc.measure(pathlib.Path(cli), daemon_argv=None)
        measured["error"] = "daemon_env_missing"
        for key in _DIGEST_KEYS:
            measured[key] = None
        return measured
    return dc.measure(pathlib.Path(cli), daemon_argv=[daemon])


def _static_skip(item: pytest.Item) -> bool:
    path = pathlib.Path(str(item.path))
    if path.suffix != ".py":
        return False
    cls = getattr(item, "cls", None)
    cls_name = cls.__name__ if cls is not None else None
    return rr.static_platform_skip(path, cls_name, getattr(item, "originalname", None) or item.name)


def _item_meta(item: pytest.Item) -> dict[str, Any]:
    marks = list(item.iter_markers())
    names = {mark.name for mark in marks}
    # 全部資源 marker 都要計入（P2-T13 審查修正：原實作只取第一個，多資源項目會漏計）。
    resources = [r for r in rr.RESOURCE_MARKERS if r in names]
    return {
        "platform": next((p for p in rr.PLATFORM_MARKERS if p in names), None),
        "resource": resources[0] if resources else None,
        "resources": resources,
        "is_platform_skip": rr.is_platform_skip(marks) or _static_skip(item),
    }


def ignore_on_windows(collection_path: pathlib.Path, config: pytest.Config) -> bool:
    """Windows collection 前排除模組層為 `posix_only` 的測試檔，並記入 `not_collected_platform`。"""
    if rr.effective_os_name() != "nt":
        return False
    path = pathlib.Path(collection_path)
    if path.suffix != ".py" or not path.name.startswith("test_"):
        return False
    if not rr.should_ignore_on_windows(path):
        return False
    rel = os.path.relpath(path, config.rootpath).replace(os.sep, "/")
    if rel not in _state["not_collected"]:
        _state["not_collected"].append(rel)
    return True


def _stage3_exit(code: str) -> None:
    """Stage 3 env 不合法：結束碼 2。訊息只放受控 code，不放例外文字或路徑（s3「待辦」第 1 條）。"""
    pytest.exit(f"Stage 3 run rejected: {code}", returncode=2)


def pytest_configure(config: pytest.Config) -> None:
    """``SW_STAGE3_CLI_LOG`` 已存在 → 結束碼 2：一案一個 session，觀測檔重來、不接續（design-newwork §7.2(6)）。"""
    log = os.environ.get(CLI_LOG_ENV)
    if not log or not os.path.lexists(log):
        return
    # 結束前移除舊報告：被拒絕的本次執行不得讓上一輪的 finished:true 報告冒充結果（同 sessionstart）。
    report = os.environ.get(REPORT_ENV)
    if report:
        try:
            pathlib.Path(report).unlink(missing_ok=True)
        except OSError:
            pass
    _stage3_exit("SW_STAGE3_CLI_LOG already exists")


def _load_stage3_context(raw_path: str) -> dict[str, Any]:
    """讀原位元組並以 tools.stage3.candidate_context 驗證七欄；失敗以結束碼 2 中止（U7）。"""
    try:
        raw = pathlib.Path(raw_path).read_bytes()
        # 本 plugin 可能由黑箱 conftest 以路徑載入，repo 根不一定在 sys.path（設計 §1.2、U7）。
        repo_root = str(_HERE.parent)
        if repo_root not in sys.path:
            sys.path.insert(0, repo_root)
        from tools.stage3.candidate_context import load_run_context_bytes

        context = dict(load_run_context_bytes(raw))
    except Exception as exc:
        error = type(exc).__name__
    else:
        return {"sha256": hashlib.sha256(raw).hexdigest(), "context": context}
    # 在 except 區塊外中止，不把原例外（含路徑與驗證訊息）串進 Exit 的 __context__。
    _stage3_exit(f"SW_STAGE3_RUN_CONTEXT invalid ({error})")
    raise AssertionError("unreachable")


def _finish_cli_observations(session: pytest.Session) -> None:
    """flush CLI 觀測寫入端；零呼叫時建立 0 位元組檔；寫入失敗使結束碼非 0（fail closed）。"""
    log = os.environ.get(CLI_LOG_ENV)
    if not log:
        return
    failure: str | None = None
    module = sys.modules.get(CLI_OBSERVATIONS_MODULE)
    if module is not None:
        try:
            module.flush()
            failure = module.write_error()
        except Exception as exc:
            failure = type(exc).__name__
    try:
        with open(log, "ab"):
            pass
    except OSError as exc:
        failure = failure or type(exc).__name__
    if failure is not None:
        print(f"Stage 3 CLI observation log incomplete ({failure})", file=sys.stderr)
        if session.exitstatus == 0:
            session.exitstatus = 1


def _parts_dir_valid(parts: str | None, target: str) -> bool:
    """part 檔目錄存在，且標記檔記錄的目標檔與本行程的 ``SW_STAGE3_INSTANCE_ROOTS`` 相同（殘留的舊 env 不算）。"""
    if not parts:
        return False
    try:
        return pathlib.Path(parts, _ROOTS_PARTS_MARKER).read_text(encoding="utf-8") == target
    except OSError:
        return False


def _start_instance_roots() -> None:
    """sessionstart：決定本 session 是最外層（owner）還是巢狀行程（child）；未設 env 時完全不動作。

    child 以 ``O_EXCL`` 依序佔用 part 檔編號（巢狀呼叫循序，編號即啟動順序），絕不寫目標檔；
    owner 建立 part 檔目錄並寫入 env，供之後啟動的子行程繼承。
    """
    target = os.environ.get(ROOTS_ENV)
    if not target:
        return
    try:
        parts = os.environ.get(ROOTS_PARTS_ENV)
        if _parts_dir_valid(parts, target):
            for index in range(10000):
                slot = pathlib.Path(str(parts), f"{index:04d}.json")
                try:
                    os.close(os.open(slot, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
                except FileExistsError:
                    continue
                _state["roots_role"] = "child"
                _state["roots_part"] = str(slot)
                return
            raise OSError("no free instance roots part slot")
        parts_dir = tempfile.mkdtemp(prefix="sw-roots-parts-")
        _state["roots_parts_dir"] = parts_dir
        pathlib.Path(parts_dir, _ROOTS_PARTS_MARKER).write_text(target, encoding="utf-8")
        os.environ[ROOTS_PARTS_ENV] = parts_dir
        _state["roots_role"] = "owner"
    except Exception as exc:
        _state["roots_failure"] = type(exc).__name__


def _session_instance_roots(session: pytest.Session) -> list[tuple[str, str]]:
    """本 session 的 ``(label, path)``：basetemp 在前，其後是登記順序；已出現的路徑不重複列出（N1a-3）。

    不呼叫 ``getbasetemp()``：指定 ``--basetemp`` 時它的第一次呼叫會先刪除再重建該目錄。沒指定時只讀已經存在的
    basetemp（pytest 為 ``tmp_path`` 建立的預設目錄），沒用到就不列。
    """
    roots: list[tuple[str, str]] = []
    given = session.config.option.basetemp
    if given:
        roots.append(("basetemp", str((session.config.invocation_params.dir / str(given)).resolve())))
    else:
        existing = getattr(getattr(session.config, "_tmp_path_factory", None), "_basetemp", None)
        if existing:
            roots.append(("basetemp", str(pathlib.Path(existing).resolve())))
    module = sys.modules.get(INSTANCE_ROOTS_MODULE)
    if module is not None:
        roots.extend(module.registered())
    seen: set[str] = set()
    unique: list[tuple[str, str]] = []
    for label, path in roots:
        key = os.path.normcase(path)
        if key not in seen:
            seen.add(key)
            unique.append((label, path))
    return unique


def _roots_document(rows: list[tuple[str, str]]) -> bytes:
    text = json.dumps(
        {"schema_version": INSTANCE_ROOTS_SCHEMA, "roots": [{"label": label, "path": path} for label, path in rows]},
        ensure_ascii=False, indent=2, sort_keys=True,
    ) + "\n"
    return text.encode("utf-8")


def _read_parts(parts_dir: str) -> list[list[tuple[str, str]]]:
    """依編號讀取子 session 的 part 檔；空檔（子行程在寫出前就結束）略過，格式不合視為失敗。"""
    parts: list[list[tuple[str, str]]] = []
    for name in sorted(os.listdir(parts_dir)):
        if _ROOTS_PART_NAME.fullmatch(name) is None:
            continue
        raw = pathlib.Path(parts_dir, name).read_bytes()
        if not raw:
            continue
        document = json.loads(raw.decode("utf-8"))
        rows = document["roots"]
        if document["schema_version"] != INSTANCE_ROOTS_SCHEMA or not isinstance(rows, list):
            raise ValueError("bad part document")
        parts.append([(str(row["label"]), str(row["path"])) for row in rows])
    return parts


def _merge_instance_roots(own: list[tuple[str, str]], parts: list[list[tuple[str, str]]]) -> list[tuple[str, str]]:
    """owner 自己的根在前，其後是各 part（啟動順序）；同一路徑只留第一次。

    子 session 的 label 依種類接續 owner 的計數重新編號（``iso-0`` 已被 owner 使用，子 session 的 ``iso-0`` 變 ``iso-1``），
    子 session 的 ``basetemp`` 改用 ``child_basetemp`` 種類，所以 label 在合併後唯一；同一份測試碼在 A、B 兩側
    產生相同的 label 序列。
    """
    rows = list(own)
    seen = {os.path.normcase(path) for _label, path in rows}
    used = {label for label, _path in rows}
    counters: dict[str, int] = {}
    for label, _path in rows:
        match = _ROOT_LABEL_COUNTED.fullmatch(label)
        if match:
            counters[match.group(1)] = max(counters.get(match.group(1), 0), int(match.group(2)) + 1)
    for part in parts:
        for label, path in part:
            key = os.path.normcase(path)
            if key in seen:
                continue
            match = _ROOT_LABEL_COUNTED.fullmatch(label)
            kind = "child_basetemp" if label == "basetemp" else (match.group(1) if match else "child_root")
            index = counters.get(kind, 0)
            candidate = f"{kind}-{index}"
            while candidate in used or _ROOT_LABEL_VALID.fullmatch(candidate) is None:
                if _ROOT_LABEL_VALID.fullmatch(candidate) is None:
                    kind = "child_root"
                index = max(index, counters.get(kind, 0)) + 1
                candidate = f"{kind}-{index}"
            counters[kind] = index + 1
            seen.add(key)
            used.add(candidate)
            rows.append((candidate, path))
    return rows


def _finish_instance_roots(session: pytest.Session) -> None:
    """sessionfinish：最外層寫出 ``SW_STAGE3_INSTANCE_ROOTS`` 指向的 roots 檔（N1a-10），巢狀行程只寫自己的 part 檔。

    順序：basetemp 在前，其後是登記順序，最後是各巢狀 session 的根（見 ``_merge_instance_roots``）。
    未設 env 時完全不動作。
    """
    target = os.environ.get(ROOTS_ENV)
    if not target:
        return
    failure: str | None = _state.get("roots_failure")
    parts_dir = _state.get("roots_parts_dir")
    try:
        if failure is None:
            own = _session_instance_roots(session)
            if _state.get("roots_role") == "child":
                pathlib.Path(_state["roots_part"]).write_bytes(_roots_document(own))
            else:
                rows = _merge_instance_roots(own, _read_parts(parts_dir) if parts_dir else [])
                out = pathlib.Path(target)
                out.parent.mkdir(parents=True, exist_ok=True)
                with open(out, "wb") as handle:
                    handle.write(_roots_document(rows))
    except Exception as exc:
        failure = type(exc).__name__
    finally:
        if parts_dir:
            shutil.rmtree(parts_dir, ignore_errors=True)
            if os.environ.get(ROOTS_PARTS_ENV) == parts_dir:
                os.environ.pop(ROOTS_PARTS_ENV, None)
    if failure is not None:
        print(f"Stage 3 instance roots file incomplete ({failure})", file=sys.stderr)
        if session.exitstatus == 0:
            session.exitstatus = 1


def pytest_sessionstart(session: pytest.Session) -> None:
    _reset()
    _start_instance_roots()
    path = os.environ.get(REPORT_ENV)
    if path:
        _state["report_path"] = path
        # 先移除上一次執行留下的報告：被 kill 的本次執行不得讓舊的 finished:true 報告冒充結果（P2-T13 審查修正）。
        pathlib.Path(path).unlink(missing_ok=True)
    # 設了就驗（不論有沒有 SW_RESOURCE_REPORT）；舊報告已在上面先刪除，驗證失敗不留任何報告（U7）。
    if CONTEXT_ENV in os.environ:
        _state["stage3_context"] = _load_stage3_context(os.environ[CONTEXT_ENV])
    if not path:
        return
    if rr.effective_platform() == "windows":
        _state["windows_git_start"] = _windows_git_snapshot(
            session.config.rootpath, _report_output_paths(session.config, path)
        )
    _state["deployed_start"] = _measure_deployed()


def pytest_collection_finish(session: pytest.Session) -> None:
    _state["collected"] = [item.nodeid for item in session.items]
    for item in session.items:
        _state["meta"][item.nodeid] = _item_meta(item)


def pytest_deselected(items: list[pytest.Item]) -> None:
    for item in items:
        _state["deselected"].append(item.nodeid)


@pytest.hookimpl(wrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call: Any):
    report = yield
    if report.skipped:
        meta = _state["meta"].get(item.nodeid) or _item_meta(item)
        if meta["is_platform_skip"]:
            report.sw_skip_kind = "platform"
        elif item.stash.get(CAPABILITY_SKIP, False):
            report.sw_skip_kind = "capability"
        else:
            report.sw_skip_kind = "other"
    return report


def _phase_outcome(row: dict[str, Any]) -> str | None:
    """彙總一列的結果；回傳 None 表示該次執行沒有可記錄的結果（例如 --setup-only 未進入 call）。

    `passed` 只在 setup／call／teardown 都實際 passed 時才給（P2-T13 審查修正：原實作把未執行的 call 記為 passed）。
    subtest 失敗會把整列記為 failed（SubtestReport 不覆寫 call phase）。
    """
    phases = row["phases"]
    if phases["setup"] == "failed" or phases["teardown"] == "failed":
        return "error"
    if row.get("subtest_failed"):
        return "failed"
    if row["xfail"]:
        if phases["call"] == "skipped":
            return "xfailed"
        if phases["call"] == "passed":
            return "xpassed"
    if phases["call"] == "failed":
        return "failed"
    if "skipped" in (phases["setup"], phases["call"]) or row.get("subtest_skipped"):
        return "skipped"
    if phases["setup"] == "passed" and phases["call"] == "passed" and phases["teardown"] == "passed":
        return "passed"
    return None


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    if report.when == "setup":
        # 每次執行嘗試（含重跑外掛）各自一列，不以 nodeid 合併。
        _state["pending"][report.nodeid] = {
            "nodeid": report.nodeid,
            "phases": {"setup": None, "call": None, "teardown": None},
            "xfail": False,
            "skip_kind": None,
            "subtest_failed": False,
            "subtest_skipped": False,
        }
    row = _state["pending"].get(report.nodeid)
    if row is None:
        return
    if getattr(report, "context", None) is not None:
        # pytest 9 subtests：SubtestReport 另列報告，不得覆寫父測試的 call phase（否則失敗的 subtest 會記成 passed）。
        if report.outcome == "failed":
            row["subtest_failed"] = True
        elif report.skipped:
            row["subtest_skipped"] = True
            if row["skip_kind"] is None:
                row["skip_kind"] = getattr(report, "sw_skip_kind", "other")
        return
    row["phases"][report.when] = report.outcome
    if hasattr(report, "wasxfail"):
        row["xfail"] = True
    if report.skipped and row["skip_kind"] is None:
        row["skip_kind"] = getattr(report, "sw_skip_kind", "other")
    if report.when == "teardown":
        del _state["pending"][report.nodeid]
        outcome = _phase_outcome(row)
        if outcome is None:
            return  # 沒有可記錄的結果：collected 但無 results 列，由 l1_judge 判為 not_run
        _state["rows"].append(
            {
                "nodeid": row["nodeid"],
                "outcome": outcome,
                "skip_kind": row["skip_kind"] if outcome in ("skipped", "xfailed") else None,
                "phases": dict(row["phases"]),
            }
        )


def _gate_records() -> list[dict[str, Any]]:
    rows_by_id: dict[str, list[dict[str, Any]]] = {}
    for row in _state["rows"]:
        rows_by_id.setdefault(row["nodeid"], []).append(row)
    records: list[dict[str, Any]] = []
    for nodeid in _state["collected"]:
        meta = _state["meta"].get(nodeid, {})
        base = {
            "nodeid": nodeid,
            "platform": meta.get("platform"),
            "resource": meta.get("resource"),
            "resources": list(meta.get("resources", [])),
            "is_platform_skip": bool(meta.get("is_platform_skip", False)),
        }
        executed = rows_by_id.get(nodeid, [])
        if not executed:
            records.append(dict(base, outcome=None))
        for row in executed:
            records.append(dict(base, outcome=row["outcome"]))
    return records


def _write_report(path: str, report: dict[str, Any]) -> None:
    target = pathlib.Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    target.write_text(text, encoding="utf-8", newline="\n")


@pytest.hookimpl(trylast=True)
def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    _finish_cli_observations(session)
    _finish_instance_roots(session)
    summary = rr.summarize(
        _gate_records(),
        ignored=list(_state["not_collected"]),
        platform=rr.effective_platform(),
    )
    # §11.2：core_portable 禁止以平台原因 SKIP；帶平台條件 SKIP 即升為 1（不蓋掉更高語意的 exit code）。
    if summary["core_portable_platform_skips"] and session.exitstatus == 0:
        session.exitstatus = 1

    path = _state.get("report_path")
    if not path:
        return
    deployed: dict[str, Any] | None = None
    if _state.get("deployed_start") is not None:
        deployed = _deployed_module().bracket(_state["deployed_start"], _measure_deployed() or {})
    config = session.config
    # argv：sys.argv[0] 加上 pytest 實際收到的參數。以 pytest.main() 啟動時 sys.argv 為 ['-c']，
    # 只記 sys.argv 會使 selector 比對失效（P2-T13 審查修正；`python -m pytest` 下結果與原來相同）。
    invocation = [str(a) for a in config.invocation_params.args]
    uart_kind = os.environ.get("SW_UART_KIND", "native")
    if uart_kind not in {"native", "pty-fake"}:
        session.exitstatus = 1
        uart_kind = uart_kind.strip()
    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "format": FORMAT,
        "runner": "pytest",
        "platform": summary["platform"],
        "argv": [sys.argv[0], *invocation],
        "markexpr": config.option.markexpr or "",
        "counts": summary["counts"],
        "resources": summary["resources"],
        "not_collected_platform": summary["not_collected_platform"],
        "core_portable_platform_skips": summary["core_portable_platform_skips"],
        "collected": list(_state["collected"]),
        "deselected": list(_state["deselected"]),
        "results": list(_state["rows"]),
        "exit_code": session.exitstatus,
        "finished": True,
        "deployed_content": deployed,
        "uart_kind": uart_kind,
    }
    if _state.get("stage3_context") is not None:
        report["stage3_context"] = _state["stage3_context"]
    if rr.effective_platform() == "windows":
        git_start = _state.get("windows_git_start") or {"head": None, "clean": False}
        git_end = _windows_git_snapshot(config.rootpath, _report_output_paths(config, path))
        report["provenance"] = {
            "schema": "pytest-l1-provenance.v1",
            "platform": "windows",
            "git": {**git_start, "end": git_end},
        }
    _write_report(path, report)
