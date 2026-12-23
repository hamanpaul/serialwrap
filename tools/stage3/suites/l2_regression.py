"""L2 TestPilot ``serialwrap_regression`` suite adapter（Task 5B-3，design-5b3-t16a §3.1、§3.2）。

流程（全部在本側 ``run_side`` 的共用 deadline 內）：
1. 本側要交給引擎的案例清單集中成單一參數 ``engine_cases``，在任何檢查之前決定（處置表設計 DP-10）：
   沒有凍結處置表時為 ``m.case_ids`` 中屬於 regression 的子集；有處置表時再與 ``execution_plan`` 的
   ``run_ids`` 取交集，本側不跑的案寫 NA 紀錄。交集為空時到此為止：不做下列任何步驟；
2. L23-2 執行前檢查與 L2-1 testbed 檢查（任何外部命令之前；模板的 ``endpoint`` 必須等於 ``m.endpoint``）；
3. 寫 ``inst.root/testbed.yaml``（只覆寫 ``serialwrap_exe``），以 ``SW_STAGE3_TESTBED`` 傳給 plugin（L2-2）；
4. 以子程序 env 的 PATH 解析 ``testpilot``，``run serialwrap_regression --case …``（L2-4）；
5. 取 home 下新出現且唯一的 ``tp-*``（本側環境有資源標記時，目錄名必須以該標記結尾，T6-2 RS-2），
   複製到 ``report_dir/testpilot`` 並核對 ``report.json`` 位元組（L2-3、L23-7）；
   只複製一般檔與目錄，略過的項目記在 ``regression-run.json`` 的 ``omitted_entries``（T6-2 EN-4）；
6. 報告的 ``meta.plugin_root`` 必須解析到凍結 repo 的 plugin 目錄（T6-2 EN-3），
   再由副本報告建身分列並判定狀態（L23-4、L23-5、L23-8、L23-10）。
"""

from __future__ import annotations

import datetime
import hashlib
import os
import re
import shutil
import stat
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, Callable

import yaml

from tools.stage3 import proc
from tools.stage3.safe_text import exception_label
from . import SuiteRun, _read_case_rows
from . import l23_common as common


RUNNER = "regression"
LAYER = "l2"
TESTBED_ENV = "SW_STAGE3_TESTBED"
REPORT_SUBDIR = "testpilot"
RUN_RECORD = "regression-run.json"
PLUGIN = "serialwrap_regression"
# EN-4：帳密檔永遠不複製進報告。
CREDENTIALS_NAME = "creds.env"
NOT_FROZEN_NOTE = "testpilot plugin is not the frozen tree"
# RS-2：本側的隨機標記（16 個小寫十六進位字元），plugin 以它結尾命名報告目錄。
RESOURCE_TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
_RESOURCE_TAG_RE = re.compile(r"[0-9a-f]{16}")


def _parse_yaml(data: bytes) -> Any:
    return yaml.safe_load(data.decode("utf-8"))


def _authorized(m: Any) -> bool:
    auth = getattr(m, "authorization", None)
    return bool(auth is not None and auth.allow_destructive is True and auth.decision_ref)


def _testbed_checks(m: Any, document: Mapping[str, Any], engine_cases: Sequence[str], notes: list[str]) -> bool:
    """L2-1：endpoint、bench lock、boards、``allow_destructive`` 與授權／選案的一致性；全部成立才回 True。

    endpoint（L23-3、P-5；審查 STAGE3-2f0bf34-1）：adapter 只覆寫 ``serialwrap_exe``，plugin 的本側 ``SwCli``
    從 testbed 的 ``endpoint`` 鍵取 explicit endpoint，所以模板必須自帶非空、且與 ``m.endpoint`` 逐字相等的值
    （不做 ``unix://`` 等形式的正規化）；否則 TestPilot 會連到預設或另一個 daemon。notes 不含 endpoint 值。
    """
    ok = True
    endpoint = document.get("endpoint")
    if not isinstance(endpoint, str) or not endpoint.strip():
        notes.append("testbed endpoint not configured")
        ok = False
    elif endpoint != m.endpoint:
        notes.append("testbed endpoint differs from the manifest endpoint")
        ok = False
    if not common.bench_lock_configured(document):
        notes.append("bench lock path not configured")
        ok = False
    if common.board_coms(document) != set(m.dut.boards):
        notes.append("testbed boards differ from dut boards")
        ok = False
    allow = document.get("allow_destructive")
    if not isinstance(allow, bool):
        notes.append("testbed allow_destructive is not a boolean")
        return False
    if allow and not _authorized(m):
        notes.append("testbed allows destructive cases without authorization")
        ok = False
    if not allow:
        rows = _read_case_rows(m)
        destructive = [case_id for case_id in engine_cases if rows.get(case_id, {}).get("destructive") is True]
        if destructive:
            notes.append(f"destructive cases selected but testbed forbids them: {common.ids_label(destructive)}")
            ok = False
    return ok


def static_checks(m: Any, case_ids: Sequence[str], engine_cases: Sequence[str],
                  notes: list[str]) -> dict[str, Any] | None:
    """不需要外部命令、不寫檔的檢查；全部成立才回傳凍結模板，否則回 None 並記 note。

    執行器在取得 bench 鎖之前先查一次（T6-2 L2／L3 接線設計 GT-2），``run`` 執行前照常再查一次。
    """
    del case_ids  # 介面與 L3 一致；L2 不需要處置前的案例清單
    frozen = getattr(m.suite, "testbed_template", None)
    document = common.precheck(m, layer=LAYER, frozen=frozen, label="testbed template", parse=_parse_yaml,
                               kind="YAML mapping", notes=notes)
    if document is None or not _testbed_checks(m, document, engine_cases, notes):
        return None
    return document


def _home(env: Mapping[str, str]) -> Path | None:
    """L2-3：子程序的 home（POSIX 取 ``HOME``，Windows 取 ``USERPROFILE``）。"""
    value = env.get("USERPROFILE") if os.name == "nt" else env.get("HOME")
    if not isinstance(value, str) or not value.strip():
        return None
    return Path(value)


def _tp_dirs(root: Path) -> set[str]:
    try:
        return {path.name for path in root.iterdir() if path.name.startswith("tp-") and path.is_dir()}
    except FileNotFoundError:
        return set()


def _plugin_is_frozen(repo_root: Any, report: Mapping[str, Any]) -> bool:
    """EN-3：plugin 自己記的目錄（``meta.plugin_root``）解析後必須就是凍結 repo 的 plugin 目錄。

    缺值、不是絕對路徑或解析失敗都算不符（查不清楚一律不採用報告）。
    """
    meta = report.get("meta")
    recorded = meta.get("plugin_root") if isinstance(meta, Mapping) else None
    if not isinstance(recorded, str) or not os.path.isabs(recorded):
        return False
    try:
        expected = (Path(repo_root) / "regression" / PLUGIN).resolve(strict=True)
        return Path(recorded).resolve(strict=True) == expected
    except (OSError, ValueError, RuntimeError):
        return False


def _omitted_kind(path: str, name: str) -> str | None:
    """EN-4：只複製一般檔與目錄。回傳要略過的種類，照常複製時回 None；``lstat`` 失敗照常拋出（走複製失敗）。"""
    info = os.lstat(path)
    mode = info.st_mode
    if stat.S_ISLNK(mode):
        return "symlink"
    if getattr(info, "st_reparse_tag", 0) == getattr(stat, "IO_REPARSE_TAG_MOUNT_POINT", -1):
        return "junction"
    if stat.S_ISDIR(mode):
        return None
    if stat.S_ISREG(mode):
        # Windows 檔名不分大小寫，任何大小寫的帳密檔都不得帶出。
        return "credentials" if name.casefold() == CREDENTIALS_NAME else None
    if stat.S_ISFIFO(mode):
        return "fifo"
    if stat.S_ISSOCK(mode):
        return "socket"
    if stat.S_ISBLK(mode) or stat.S_ISCHR(mode):
        return "device"
    return "other"


def _copy_report(source: Path, target: Path, omitted: list[dict[str, str]]) -> None:
    """EN-4：複製報告目錄；略過的項目只記相對路徑與種類（不記連結目標與內容）。"""

    def ignore(directory: str, names: list[str]) -> list[str]:
        skipped: list[str] = []
        for name in names:
            path = os.path.join(directory, name)
            kind = _omitted_kind(path, name)
            if kind is not None:
                omitted.append({"path": Path(path).relative_to(source).as_posix(), "kind": kind})
                skipped.append(name)
        return skipped

    shutil.copytree(source, target, symlinks=True, ignore=ignore)


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def run(
    m: Any,
    side: Any,
    inst: Any,
    *,
    run: Callable[..., Any],
    spawn: Callable[..., Any],
    now: Callable[[], str],
    probe: Any,
    case_ids: Sequence[str],
    not_before: int | None = None,
    clock: Callable[[], float] = time.monotonic,
    started_at: float,
) -> SuiteRun:
    """執行本側 regression 子集；``case_ids`` 是 ``run_side`` 依凍結 cases.yaml 分到 regression 的案例。"""
    del spawn, probe, not_before  # L2 不啟動背景程序、不做行程掃描（介面與其他 adapter 一致）
    report_dir = Path(inst.report_dir).resolve()
    notes: list[str] = []
    identity = common.base_identity(m)
    if not case_ids:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, ("no regression cases to run",))
    # 本側要交給引擎的案例清單（單一參數）：依凍結處置表決定，早於任何檢查、寫檔與外部命令（DP-10）。
    selection = common.select_cases(m, side, case_ids, runner=RUNNER, report_dir=report_dir, notes=notes)
    if selection is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, tuple(dict.fromkeys(notes)))
    engine_cases = selection.engine_cases

    def finish(status: str, rc: int | None) -> SuiteRun:
        return SuiteRun(selection.status(status), rc, report_dir, identity, tuple(dict.fromkeys(notes)))

    if not engine_cases:
        # 處置表規定本側一案都不跑：只寫 NA 紀錄，比照 L1.5 adapter「只有 NA」的結果。
        return finish("PASS", None)

    document = static_checks(m, case_ids, engine_cases, notes)
    if document is None:
        return finish("INFRA_ERROR", None)

    context = common.context_path(m)
    if context is None:
        notes.append(f"run context unavailable (cases: {common.ids_label(engine_cases)})")
        return finish("INFRA_ERROR", None)

    # RS-2：格式不符的標記不能當身分用，啟動 TestPilot 之前就拒絕。
    tag = inst.env.get(RESOURCE_TAG_ENV)
    if tag is not None and not _RESOURCE_TAG_RE.fullmatch(tag):
        notes.append("resource tag is invalid")
        return finish("INFRA_ERROR", None)

    remaining = common.remaining_s(m, started_at, clock)
    if not remaining > 0:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        return finish("INFRA_ERROR", None)

    # L2-1／L2-2：testbed 寫在 inst.root 之下，只覆寫 serialwrap_exe；不寫進 plugin 目錄、不用 --testbed。
    root = Path(inst.root).resolve()
    testbed = root / "testbed.yaml"
    written = dict(document)
    written["serialwrap_exe"] = str(side.cli_exe)
    try:
        testbed.parent.mkdir(parents=True, exist_ok=True)
        testbed.write_text(yaml.safe_dump(written, sort_keys=False, allow_unicode=True), encoding="utf-8")
        testbed.resolve().relative_to(root)
    except (OSError, ValueError) as exc:
        notes.append(f"testbed write failed: {exception_label(exc)}")
        return finish("INFRA_ERROR", None)

    child_env = dict(inst.env)
    child_env[common.CONTEXT_ENV] = str(context)
    child_env[TESTBED_ENV] = str(testbed)
    home = _home(child_env)
    if home is None:
        notes.append("testpilot home directory not configured")
        return finish("INFRA_ERROR", None)
    tp_root = home / "b-log" / "regression-reports"
    before = _tp_dirs(tp_root)

    engine = shutil.which("testpilot", path=child_env.get("PATH", ""))
    if engine is None:
        notes.append("testpilot not found")
        return finish("INFRA_ERROR", None)
    argv = [engine, "run", PLUGIN]
    for case_id in engine_cases:
        argv.extend(["--case", case_id])

    remaining = common.remaining_s(m, started_at, clock)
    if not remaining > 0:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        return finish("INFRA_ERROR", None)

    record: dict[str, Any] = {
        "runner": RUNNER,
        "engine": engine,
        "argv": list(argv),
        "env_keys": sorted(child_env),
        "testbed": str(testbed),
        "started_at_utc": _utc_now(),
    }
    rc: int | None = None
    try:
        result = run(argv, env=child_env, timeout=remaining, bytes_output=True,
                     **proc.engine_run_options(child_env))
        rc = result.rc if isinstance(result.rc, int) and not isinstance(result.rc, bool) else None
        timed_out = bool(result.timed_out)
    except Exception as exc:
        notes.append(f"testpilot launch failed: {exception_label(exc)}")
        timed_out = False
        result = None
    record["finished_at_utc"] = _utc_now()
    record["rc"] = rc
    record["timed_out"] = timed_out
    status = "INFRA_ERROR"
    try:
        status = _collect(m, side, report_dir, tp_root, before, engine_cases, rc, timed_out,
                          launched=result is not None, identity=identity, notes=notes, record=record, tag=tag)
    finally:
        try:
            common.write_json(report_dir / RUN_RECORD, record)
        except OSError as exc:
            notes.append(f"{RUN_RECORD} write failed: {exception_label(exc)}")
            status = "FAIL" if status == "FAIL" else "INFRA_ERROR"
    return finish(status, rc)


def _collect(
    m: Any,
    side: Any,
    report_dir: Path,
    tp_root: Path,
    before: set[str],
    engine_cases: Sequence[str],
    rc: int | None,
    timed_out: bool,
    *,
    launched: bool,
    identity: dict[str, Any],
    notes: list[str],
    record: dict[str, Any],
    tag: str | None,
) -> str:
    """辨識新的 tp-* 目錄、複製並判讀報告；回傳本側 status。"""
    if not launched:
        return "INFRA_ERROR"
    fresh = sorted(_tp_dirs(tp_root) - before)
    if timed_out:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        # R9：逾時判定與報告核對分開。沒有唯一的新報告時只留逾時說明；有的話照常複製與核對。
        if len(fresh) != 1 or not (tp_root / fresh[0] / "report.json").is_file():
            return "INFRA_ERROR"
    if len(fresh) != 1:
        notes.append(f"testpilot report dir ambiguous ({len(fresh)} new)")
        if rc not in (None, 0):
            notes.append(f"testpilot rc={rc}")
        return "INFRA_ERROR"
    # RS-2：只收帶本側標記的目錄；唯一的新目錄沒帶標記就是別人的報告，不複製、不記來源。
    if tag is not None and not fresh[0].endswith(f"-{tag}"):
        notes.append("testpilot report dir does not carry the side resource tag")
        if rc not in (None, 0):
            notes.append(f"testpilot rc={rc}")
        return "INFRA_ERROR"
    source = tp_root / fresh[0]
    record["source_dir"] = str(source)
    target = report_dir / REPORT_SUBDIR
    source_report = source / "report.json"
    # EN-4：報告目錄本身與 report.json 都不得是連結（``is_file``／``copytree`` 會跟隨根目錄的連結）。
    problem: str | None = None
    if source.is_symlink():
        problem = "testpilot report dir is not a regular directory"
    else:
        try:
            if not stat.S_ISREG(os.lstat(source_report).st_mode):
                problem = "testpilot report.json is not a regular file"
        except OSError:
            problem = "testpilot report.json missing"
    if problem is not None:
        notes.append(problem)
        if rc not in (None, 0):
            notes.append(f"testpilot rc={rc}")
        return "INFRA_ERROR"
    # 先掛進紀錄再複製：複製到一半失敗時，已略過的項目仍寫進 regression-run.json。
    omitted: list[dict[str, str]] = []
    record["omitted_entries"] = omitted
    try:
        if target.exists():
            raise FileExistsError("report copy target already exists")
        _copy_report(source, target, omitted)
        source_sha = hashlib.sha256(source_report.read_bytes()).hexdigest()
        copied_sha = common.file_sha256(target / "report.json")
    except (OSError, shutil.Error) as exc:
        notes.append(f"report copy failed: {exception_label(exc)}")
        return "INFRA_ERROR"
    finally:
        omitted.sort(key=lambda entry: entry["path"])
    record["report_sha256"] = source_sha
    if copied_sha != source_sha:
        notes.append("report copy differs from the engine output")
        return "INFRA_ERROR"
    report = common.read_report(target / "report.json")
    if report is None:
        notes.append("testpilot report.json is not a JSON object")
        if rc not in (None, 0):
            notes.append(f"testpilot rc={rc}")
        return "INFRA_ERROR"
    # EN-3：不是凍結樹的 plugin 產生的報告一律不採用；逾時的現存報告也一樣，因此放在逾時分支之前。
    if not _plugin_is_frozen(m.repo_root, report):
        notes.append(NOT_FROZEN_NOTE)
        if rc not in (None, 0):
            notes.append(f"testpilot rc={rc}")
        return "INFRA_ERROR"
    judged: dict[str, Any] = {
        "layer": LAYER, "runner": RUNNER, "report_path": f"{REPORT_SUBDIR}/report.json",
        "engine_cases": engine_cases, "identity": identity, "notes": notes,
    }
    if timed_out:
        return common.judge_timed_out_report(m, side, report, **judged)
    verifiable, failed = common.judge_report(m, side, report, **judged)
    if rc is None:
        notes.append("testpilot rc unavailable")
        return "INFRA_ERROR"
    if rc != 0:
        # TestPilot 的 rc 語意由外部套件定義：有報告就依報告判定，另記 rc（L23-8）。
        notes.append(f"testpilot rc={rc}")
    if not verifiable:
        return "INFRA_ERROR"
    return "FAIL" if failed else "PASS"


__all__ = ["REPORT_SUBDIR", "RUNNER", "RUN_RECORD", "TESTBED_ENV", "run"]
