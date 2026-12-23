"""Task 5B-3 L2／L3 suite adapter 的替身（``tests/test_stage3_suites_l23.py`` 用）。

依 design-5b3-t16a §5.1 與 U10 模式（s3:1610）：
- 單向 import ``fakes_suites``；``fakes_suites.ab_env(layer="l2"|"l3")`` 只在 ``registered()`` 的 context 內
  經 ``fakes_suites.layer_env_builder`` 接到本檔的 ``build_env``，離開即還原。
- 假 repo 另放 L2 testbed 與 L3 realhw config 的凍結模板（``stage3-templates/``，不在 ``regression``／``realhw``
  工具樹內），manifest 帶合法 explicit endpoint，L3 的 tier 為 ``p0,p1,remote``（設計 §6.1 的替身改動由實作端做；
  本檔以 manifest 覆寫達成，不改 ``tests/stage3_fakes.py``）。
- 引擎替身（TestPilot 與 ``python -m realhw``）只寫合成報告，不啟動任何程序：TestPilot 替身在子程序 env 的
  home 下建 ``b-log/regression-reports/tp-*``；realhw 替身寫到 ``--report-dir``。報告 ``meta`` 依產生端規則
  P-1～P-6 的形狀（``cli_identity``、``stage3_context``、``deployed_content``（含起訖兩筆 ``daemon_live``）、
  ``daemon_identity``、``safety``），``deployed_content`` 以真的 ``realhw.deployed_content.measure`` 量測替身 bundle。
- 監管探測替身：``supervision-mode``、``systemctl``（user／system 兩個 scope）、``schtasks /Query``。
- ``no_real_processes()``：在 ``run_side`` 期間把 ``subprocess`` 的啟動函式換成會丟 ``AssertionError`` 的替身，
  確保 adapter 只經注入的 ``run``／``spawn`` 呼叫外部命令（絕不執行真的 testpilot、realhw、systemctl）。

D-PR1b（L2／L3 依處置表選案）另加：
- ``freeze_disposition``：依假 repo 的分母鎖寫出合成處置檔，以單檔項目凍結進 ``m.tools``；
- realhw 替身可依 ``--only`` 的案指定行為（``by_case``），可讓引擎啟動拋例外、寫出任意位元組的 ``report.json``；
  每次呼叫另存 config 位元組與寫完當下的報告目錄快照，呼叫結束時觸發 ``after_call``。
以上欄位的預設值都不改變既有測試的行為。

本檔只寫合成資料，不啟動 daemon、testpilot、realhw、systemctl、schtasks 或 git。
"""

from __future__ import annotations

import atexit
import contextlib
import dataclasses
import json
import os
import shutil
import subprocess
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Callable, Iterator, Mapping, Sequence
from unittest import mock

import yaml

import fakes_disposition as fd
import fakes_suites as fs
import stage3_fakes as fakes
from stage3_fakes import sha256_file
from tools.stage3 import ab_manifest, dut_state
from tools.stage3.proc import CmdResult


REPO_ROOT = fs.REPO_ROOT
CONTEXT_ENV = fs.CONTEXT_ENV
TESTBED_ENV = "SW_STAGE3_TESTBED"
NOW = "2026-12-19T00:00:00+00:00"
LINUX_ENDPOINT = "/run/sw-stage3-l23.sock"
WINDOWS_ENDPOINT = "tcp://127.0.0.1:48700"
FULL_TIER = "p0,p1,remote"
BENCH_LOCK = "/var/lock/sw-stage3-l23-bench.lock"
L2_TEMPLATE = "stage3-templates/l2-testbed.template.yaml"
L3_TEMPLATE = "stage3-templates/l3-realhw-config.template.json"
BOARDS = (
    {"com": "TEST0", "alias": "fake-dut-0", "serial": "fake-0", "platform": "shell"},
    {"com": "TEST1", "alias": "fake-dut-1", "serial": "fake-1", "platform": "shell"},
)
# L2 模板含 ``regression/serialwrap_regression/testbed.yaml.example`` 的全部鍵（C-03），值為替身用。
# ``endpoint``：Stage 3 的 testbed 模板必須自帶與 manifest 相同的 explicit endpoint（adapter 只覆寫
# ``serialwrap_exe``，不覆寫 endpoint；審查 STAGE3-2f0bf34-1）。這裡是 Linux 值，``l23_manifest`` 依 platform 改寫。
L2_TEMPLATE_DOC: dict[str, Any] = {
    "serialwrap_exe": "~/.local/bin/serialwrap",
    "endpoint": LINUX_ENDPOINT,
    "bench_lock_path": BENCH_LOCK,
    "human_frontend": "auto",
    "cross_os_probe_argv": [],
    "allow_destructive": True,
    "tmux_prefix": "swreg",
    "boards": [dict(board) for board in BOARDS],
    "timeouts": {"ready_wait_s": 180, "boot_wait_s": 240, "cmd_timeout_s": 12, "wal_oracle_s": 10.0},
}
# L3 模板：realhw config 的常用鍵；不含 ``uart_kind``（缺省即 native）與 ``endpoint``（由 adapter 覆寫）。
L3_TEMPLATE_DOC: dict[str, Any] = {
    "boards": [dict(board) for board in BOARDS],
    "serialwrap_exe": "serialwrap",
    "bench_lock_path": BENCH_LOCK,
    "human_frontend": "auto",
    "tmux_prefix": "realhw",
    "usbipd_exe": "",
    "win_serialwrap_exe": "",
    "cross_os_probe_argv": [],
    "timeouts": {},
    "longrun": {},
}
# schtasks /Query /FO CSV /NH 的替身輸出：沒有名稱為 serialwrap 或以 \serialwrap 開頭的工作（推論形狀，HW-02）。
SCHTASKS_ABSENT_CSV = (
    '"\\Microsoft\\Windows\\Defrag\\ScheduledDefrag","N/A","Ready"\r\n'
    '"\\GoogleUpdateTaskMachineCore","N/A","Ready"\r\n'
)
SCHTASKS_PRESENT_CSV = SCHTASKS_ABSENT_CSV + '"\\serialwrap","N/A","Running"\r\n'
# systemctl is-enabled／is-active 對不存在 unit 的回應（推論：not-found rc 4、inactive rc 3；HW-02 實機確認）。
SYSTEMD_ABSENT: dict[tuple[str, str], tuple[int, str]] = {
    ("user", "is-enabled"): (4, "not-found\n"),
    ("user", "is-active"): (3, "inactive\n"),
    ("system", "is-enabled"): (4, "not-found\n"),
    ("system", "is-active"): (3, "inactive\n"),
}
ACCEPTANCE_PREFIX = "realhw.acceptance"


def _dump_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                    encoding="utf-8", newline="\n")


def _dump_yaml(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(yaml.safe_dump(value, sort_keys=False, allow_unicode=True), encoding="utf-8", newline="\n")


def example_testbed_keys() -> set[str]:
    """回傳 repo 內 ``testbed.yaml.example`` 的頂層鍵（C-03 先核對替身模板涵蓋全部範例鍵）。"""
    path = REPO_ROOT / "regression" / "serialwrap_regression" / "testbed.yaml.example"
    return set(yaml.safe_load(path.read_text(encoding="utf-8")))


# ---------------------------------------------------------------- 假 repo 與 manifest


def _copy_tool_sources(repo: Path) -> None:
    """把真實 realhw（``*.py``）與 regression plugin 原始檔複製進假 repo，讓凍結樹含可 import 的 realhw。

    ``testbed.yaml``（本機覆寫檔）與 ``__pycache__`` 一律不複製。
    """
    sources: list[Path] = [path for path in (REPO_ROOT / "realhw").rglob("*.py")]
    plugin_root = REPO_ROOT / "regression" / "serialwrap_regression"
    sources.extend(path for path in plugin_root.rglob("*") if path.is_file())
    pyproject = REPO_ROOT / "regression" / "pyproject.toml"
    if pyproject.is_file():
        sources.append(pyproject)
    for source in sorted(sources):
        if "__pycache__" in source.parts or source.name == "testbed.yaml" or source.suffix == ".pyc":
            continue
        target = repo / source.relative_to(REPO_ROOT)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(source.read_bytes())


def write_template(repo: Path, layer: str, doc: Mapping[str, Any] | None = None) -> ab_manifest.FrozenFile:
    """寫出（或改寫）本層的凍結模板，回傳新的 ``FrozenFile``（路徑不變、SHA 重算）。"""
    if layer == "l2":
        path = Path(repo) / L2_TEMPLATE
        _dump_yaml(path, copy_doc(L2_TEMPLATE_DOC if doc is None else doc))
        rel = L2_TEMPLATE
    elif layer == "l3":
        path = Path(repo) / L3_TEMPLATE
        _dump_json(path, copy_doc(L3_TEMPLATE_DOC if doc is None else doc))
        rel = L3_TEMPLATE
    else:
        raise ValueError(f"不支援的層級：{layer!r}")
    return ab_manifest.FrozenFile(path=rel, sha256=sha256_file(path))


def copy_doc(value: Any) -> Any:
    return json.loads(json.dumps(value))


_TEMPLATES: dict[str, tuple[Path, Path]] = {}
_TEMPLATE_BASE: list[Path] = []


def _template_base() -> Path:
    if not _TEMPLATE_BASE:
        base = Path(tempfile.mkdtemp(prefix="sw-fakes-l23-"))
        atexit.register(shutil.rmtree, base, True)
        _TEMPLATE_BASE.append(base)
    return _TEMPLATE_BASE[0]


def l23_manifest(
    repo: Path,
    *,
    layer: str,
    platform: str = "linux",
    acceptance_state: str = "current",
    **overrides: Any,
) -> tuple[Path, Any]:
    """建立含真實 realhw／regression 原始碼、凍結模板與合法 endpoint 的 L2／L3 假 repo 與 manifest。

    預設 ``case_ids`` 為 T1 鎖的該出口完整分母；``overrides`` 以 dotted key 傳給 ``write_ab_manifest``。
    以參數組合為鍵快取第一次建好的 repo，之後複製範本再重新 ``load_manifest``（同 ``fakes_suites.l15_manifest``）。
    """
    if layer not in {"l2", "l3"}:
        raise ValueError(f"不支援的層級：{layer!r}")
    repo = Path(repo)
    key = json.dumps({"layer": layer, "platform": platform, "acceptance_state": acceptance_state,
                      "overrides": overrides}, sort_keys=True, ensure_ascii=False)
    fresh = not repo.exists()
    if fresh and key in _TEMPLATES:
        template, rel = _TEMPLATES[key]
        shutil.copytree(template, repo, symlinks=True)
        path = repo / rel
        return path, ab_manifest.load_manifest(path, repo_root=repo)
    repo.mkdir(parents=True, exist_ok=True)
    _copy_tool_sources(repo)
    endpoint = LINUX_ENDPOINT if platform == "linux" else WINDOWS_ENDPOINT
    template_doc: dict[str, Any] | None = None
    if layer == "l2":
        # L2 模板的 endpoint 與 manifest 的 explicit endpoint 相同（adapter 檢查兩者一致，不覆寫）。
        template_doc = copy_doc(L2_TEMPLATE_DOC)
        override = overrides.get("endpoint")
        template_doc["endpoint"] = override if isinstance(override, str) else endpoint
    frozen = write_template(repo, layer, template_doc)
    values: dict[str, Any] = {"endpoint": endpoint}
    if layer == "l2":
        values["suite.testbed_template"] = {"path": frozen.path, "sha256": frozen.sha256}
    else:
        values["suite.realhw_config_template"] = {"path": frozen.path, "sha256": frozen.sha256}
        values["suite.tier"] = FULL_TIER
    values.update(overrides)
    path = fakes.write_ab_manifest(repo, layer=layer, platform=platform, acceptance_state=acceptance_state, **values)
    fs._install_schemas(repo)
    if fresh:
        template = _template_base() / f"t{len(_TEMPLATES)}" / "repo"
        shutil.copytree(repo, template, symlinks=True)
        _TEMPLATES[key] = (template, path.relative_to(repo))
    return path, ab_manifest.load_manifest(path, repo_root=repo)


def with_template(m: Any, doc: Mapping[str, Any]) -> Any:
    """改寫假 repo 內的凍結模板並回傳記憶體中更新 SHA 的 manifest（模擬擁有者凍結了另一份模板）。"""
    frozen = write_template(Path(m.repo_root), m.layer, doc)
    field_name = "testbed_template" if m.layer == "l2" else "realhw_config_template"
    return dataclasses.replace(m, suite=dataclasses.replace(m.suite, **{field_name: frozen}))


def with_suite(m: Any, **values: Any) -> Any:
    return dataclasses.replace(m, suite=dataclasses.replace(m.suite, **values))


def destructive_cases(repo: Path, case_ids: Sequence[str]) -> list[str]:
    rows = fs.case_rows(Path(repo))
    return [case_id for case_id in case_ids if rows.get(case_id, {}).get("destructive") is True]


def non_destructive_cases(repo: Path, case_ids: Sequence[str]) -> list[str]:
    rows = fs.case_rows(Path(repo))
    return [case_id for case_id in case_ids if rows.get(case_id, {}).get("destructive") is not True]


def realhw_tier_ids(tier: str) -> list[str]:
    """以執行中 checkout 的 realhw registry 依 tier 選案（與凍結的 ``realhw/`` 原始碼相同）。"""
    import realhw.cases  # noqa: F401  # import 觸發 case 註冊
    from realhw import harness

    tiers = [value.strip() for value in tier.split(",") if value.strip()]
    return [case.id for case in harness.select_cases(harness.REGISTRY, tiers=tiers, only=None, skip=[])]


# ---------------------------------------------------------------- 處置表（D-PR1b）


def freeze_disposition(m: Any, fields: Mapping[str, Mapping[str, Any]]) -> tuple[Any, str]:
    """寫出合成處置檔並以單檔項目凍結進 ``m.tools``，回傳（新的 manifest, 處置檔 SHA256）。

    以假 repo 的分母鎖產生全部三元組（``fakes_disposition.rows_for``）；``fields`` 為
    ``{case_id: 欄位}``，只套在本出口、本平台的那一列。重複呼叫會改寫同一個檔，舊 manifest 隨之失效。
    """
    repo = Path(m.repo_root)
    lock = json.loads((repo / "tests" / "acceptance" / "stage3_required_cases.lock.json").read_text(encoding="utf-8"))
    rows = fd.rows_for(lock)
    for case_id, values in fields.items():
        rows = fd.replace_row(rows, m.exit_item_id, m.platform, case_id, **values)
    data = fd.write(repo / fd.CONTRACT_REL, fd.document(rows))
    digest = fd.sha256(data)
    kept = tuple(item for item in m.tools if item.path != fd.CONTRACT_REL)
    frozen = ab_manifest.FrozenFile(path=fd.CONTRACT_REL, sha256=digest)
    return dataclasses.replace(m, tools=(*kept, frozen)), digest


# ---------------------------------------------------------------- 引擎替身


@dataclass
class EngineBehavior:
    """單側引擎替身的行為；預設為「報告完整、全 PASS、身分量測完整」。"""

    rc: int | None = None
    write_report: bool = True
    tp_dirs: int = 1
    verdicts: dict[str, str] = field(default_factory=dict)
    extra_ids: tuple[str, ...] = ()
    results_override: list[dict[str, Any]] | None = None
    drop_meta: tuple[str, ...] = ()
    meta_patch: Callable[[dict[str, Any]], None] | None = None
    deployed: Path | None = None
    live: list[dict[str, Any]] | None = None
    end_pid: int | None = None
    context: Mapping[str, Any] | None = None
    timed_out: bool = False
    # 照常寫完整報告後才逾時（rc -1，同 ``proc.run_cmd``）；``timed_out`` 則是沒寫報告就逾時。
    timeout_after_report: bool = False
    # 以下只影響 realhw 替身。
    launch_error: BaseException | None = None
    raw_report: str | None = None


def _flag_value(argv: Sequence[str], flag: str) -> str | None:
    for index, token in enumerate(argv):
        if token == flag and index + 1 < len(argv):
            return argv[index + 1]
        if token.startswith(flag + "="):
            return token.partition("=")[2]
    return None


def _cmd(rc: int = 0, stdout: str = "", *, bytes_output: bool = False, timed_out: bool = False) -> CmdResult:
    out: Any = stdout.encode("utf-8") if bytes_output else stdout
    err: Any = b"" if bytes_output else ""
    return CmdResult(rc=rc, stdout=out, stderr=err, elapsed_s=1.0, timed_out=timed_out)


class EngineFake:
    """TestPilot 與 ``python -m realhw`` 的替身；依 argv／env 寫報告，記錄每次呼叫。"""

    def __init__(self, repo: Path, *, pids: Mapping[str, int]) -> None:
        self.repo = Path(repo)
        self.pids = dict(pids)
        self.behavior = EngineBehavior()
        self.by_side: dict[str, EngineBehavior] = {}
        # realhw 逐案呼叫（``--only <id>``）時依案指定的行為；優先於 by_side。
        self.by_case: dict[str, EngineBehavior] = {}
        # 每次 realhw 呼叫結束（含啟動失敗）時以該次紀錄呼叫一次。
        self.after_call: Callable[[dict[str, Any]], None] | None = None
        self.invocations: list[dict[str, Any]] = []
        self.report_paths: list[Path] = []
        self._seq = 0

    def set(self, side: str | None = None, **values: Any) -> EngineBehavior:
        if side is None:
            self.behavior = dataclasses.replace(self.behavior, **values)
            return self.behavior
        current = self.by_side.get(side, dataclasses.replace(self.behavior))
        self.by_side[side] = dataclasses.replace(current, **values)
        return self.by_side[side]

    def set_case(self, case_id: str, **values: Any) -> EngineBehavior:
        """``--only <case_id>`` 那一次 realhw 呼叫改用的行為（以預設行為為底）。"""
        self.by_case[case_id] = dataclasses.replace(self.by_case.get(case_id, self.behavior), **values)
        return self.by_case[case_id]

    def behavior_for(self, side: str | None, only: str | None = None) -> EngineBehavior:
        if only is not None and only in self.by_case:
            return self.by_case[only]
        return self.by_side.get(side or "", self.behavior)

    # -- TestPilot

    def testpilot(self, argv: list[str], env: Mapping[str, str], *, bytes_output: bool) -> CmdResult:
        side = env.get("SW_STAGE3_SIDE")
        behavior = self.behavior_for(side)
        case_ids = [argv[index + 1] for index, token in enumerate(argv) if token == "--case" and index + 1 < len(argv)]
        record: dict[str, Any] = {"engine": "testpilot", "argv": list(argv), "side": side, "case_ids": case_ids,
                                  "tp_dirs": []}
        self.invocations.append(record)
        if behavior.timed_out:
            return _cmd(-9, bytes_output=bytes_output, timed_out=True)
        # P-2：設了 context 卻沒有 testbed 時 plugin 拒跑（PreflightRefused），不寫報告。
        if env.get(CONTEXT_ENV) and not env.get(TESTBED_ENV):
            return _cmd(1, bytes_output=bytes_output)
        home = env.get("HOME") or env.get("USERPROFILE")
        testbed_path = env.get(TESTBED_ENV)
        if not home or not testbed_path:
            return _cmd(1, bytes_output=bytes_output)
        testbed = yaml.safe_load(Path(testbed_path).read_text(encoding="utf-8"))
        cli = Path(str(testbed["serialwrap_exe"]))
        report = self._report(behavior, case_ids, cli, env, tiers="regression") if behavior.write_report else None
        root = Path(home) / "b-log" / "regression-reports"
        for _ in range(behavior.tp_dirs):
            self._seq += 1
            tp_dir = root / f"tp-261219-{self._seq:06d}"
            tp_dir.mkdir(parents=True, exist_ok=False)
            record["tp_dirs"].append(tp_dir)
            if report is not None:
                self._write_report(tp_dir, report)
        if behavior.timeout_after_report:
            return _cmd(-1, bytes_output=bytes_output, timed_out=True)
        rc = behavior.rc if behavior.rc is not None else 0
        return _cmd(rc, bytes_output=bytes_output)

    # -- realhw

    def realhw(self, argv: list[str], env: Mapping[str, str], *, bytes_output: bool) -> CmdResult:
        side = env.get("SW_STAGE3_SIDE")
        config = _flag_value(argv, "--config")
        tier = _flag_value(argv, "--tier")
        only = _flag_value(argv, "--only")
        report_dir = _flag_value(argv, "--report-dir")
        behavior = self.behavior_for(side, only)
        record: dict[str, Any] = {"engine": "realhw", "argv": list(argv), "side": side, "config": config,
                                  "tier": tier, "only": only, "report_dir": report_dir,
                                  "config_bytes": None, "files": {}}
        if config is not None and Path(config).is_file():
            record["config_bytes"] = Path(config).read_bytes()
        self.invocations.append(record)
        try:
            return self._realhw_result(behavior, record, env, bytes_output=bytes_output)
        finally:
            if self.after_call is not None:
                self.after_call(record)

    def _realhw_result(self, behavior: EngineBehavior, record: dict[str, Any], env: Mapping[str, str],
                       *, bytes_output: bool) -> CmdResult:
        config, tier, only = record["config"], record["tier"], record["only"]
        report_dir = record["report_dir"]
        if behavior.launch_error is not None:
            raise behavior.launch_error
        if behavior.timed_out:
            return _cmd(-9, bytes_output=bytes_output, timed_out=True)
        if config is None or report_dir is None:
            return _cmd(2, bytes_output=bytes_output)
        cfg = json.loads(Path(config).read_text(encoding="utf-8"))
        case_ids = [only] if only else realhw_tier_ids(tier or "p0")
        cli = Path(str(cfg["serialwrap_exe"]))
        report = self._report(behavior, case_ids, cli, env, tiers=tier or "p0")
        if behavior.results_override is not None:
            report["results"] = copy_doc(behavior.results_override)
        if behavior.write_report:
            directory = Path(report_dir)
            self._write_report(directory, report)
            if behavior.raw_report is not None:
                (directory / "report.json").write_text(behavior.raw_report, encoding="utf-8", newline="\n")
            # 寫完當下的快照：adapter 可能直接指定最終保存位置，事後讀檔無法證明「未被改寫」。
            record["files"] = {path.relative_to(directory).as_posix(): path.read_bytes()
                               for path in sorted(directory.rglob("*")) if path.is_file()}
        if behavior.timeout_after_report:
            return _cmd(-1, bytes_output=bytes_output, timed_out=True)
        if behavior.rc is not None:
            rc = behavior.rc
        else:
            rc = 1 if any(row.get("verdict") == "FAIL" for row in report["results"]) else 0
        return _cmd(rc, bytes_output=bytes_output)

    # -- 報告內容

    def _write_report(self, directory: Path, report: Mapping[str, Any]) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        # 與 realhw.harness.write_reports 相同的編排（indent=1、非 ASCII 原樣）。
        (directory / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=1),
                                               encoding="utf-8", newline="\n")
        (directory / "report.md").write_text("# 替身報告\n", encoding="utf-8", newline="\n")
        results = report.get("results") or []
        first = next((row.get("id") for row in results if isinstance(row, Mapping)), None)
        if isinstance(first, str):
            evidence = directory / first
            evidence.mkdir(parents=True, exist_ok=True)
            (evidence / "evidence.log").write_text(f"替身證據：{first}\n", encoding="utf-8", newline="\n")
        self.report_paths.append(directory / "report.json")

    def _report(self, behavior: EngineBehavior, case_ids: Sequence[str], cli: Path, env: Mapping[str, str],
                *, tiers: str) -> dict[str, Any]:
        results: list[dict[str, Any]] = []
        for case_id in [*case_ids, *behavior.extra_ids]:
            verdict = behavior.verdicts.get(case_id, "PASS")
            failed = verdict == "FAIL"
            results.append({
                "id": case_id,
                "verdict": verdict,
                "reason": "替身 FAIL" if failed else "",
                "category": "test" if failed else "",
                "reason_code": "fake_fail" if failed else "",
                "duration_s": 0.1,
                "evidence": {},
            })
        return {"meta": self._meta(behavior, cli, env, tiers=tiers), "results": results}

    def _meta(self, behavior: EngineBehavior, cli: Path, env: Mapping[str, str], *, tiers: str) -> dict[str, Any]:
        from realhw import deployed_content

        install = cli.parent.parent
        manifest = json.loads((install / "release-manifest.json").read_text(encoding="utf-8"))
        daemon = manifest["components"]["daemon"]
        launcher = install / daemon["launcher"]["path"]
        runtime = daemon.get("runtime", {}).get("path") if isinstance(daemon.get("runtime"), Mapping) else None
        # A 側的 launcher 在 POSIX 上 exec Python runtime，所以 live image 是 runtime（L23-5）；B 側是 Rust daemon。
        image = install / runtime if daemon.get("implementation") == "python" and runtime else launcher
        measure_cli = cli
        daemon_argv = [str(launcher)]
        if behavior.deployed is not None:
            measure_cli = behavior.deployed / "bin" / cli.name
            daemon_argv = [str(behavior.deployed / "bin" / launcher.name)]
            image = behavior.deployed / image.relative_to(install)
        # 替身 bundle 一律是 POSIX 佈局；比照 fakes_suites._deployed，只在量測期間把 os.name 釘成 posix。
        with mock.patch.object(deployed_content.os, "name", "posix"):
            start = deployed_content.measure(measure_cli, daemon_argv=daemon_argv, now=lambda: NOW)
            end = deployed_content.measure(measure_cli, daemon_argv=daemon_argv, now=lambda: NOW)
        side = env.get("SW_STAGE3_SIDE") or ""
        pid0 = self.pids.get(side, 4000)
        pid1 = behavior.end_pid if behavior.end_pid is not None else pid0
        if behavior.live is not None:
            live = copy_doc(behavior.live)
        else:
            live = [live_record(pid0, image), live_record(pid1, image)]
        context = behavior.context if behavior.context is not None else fs._context_from_env(env)
        meta: dict[str, Any] = {
            "version": "serialwrap 1.0.0",
            "git": "abc1234",
            "tiers": tiers,
            "started_at": "261219-000000",
            "started_at_utc": NOW,
            "cli_identity": {"configured": str(cli), "resolved": os.path.realpath(cli),
                             "sha256": sha256_file(cli), "pinned": True},
            "daemon_identity": {"pid": pid0, "version": "1.0.0", "image_path": str(image),
                                "image_sha256": sha256_file(image)},
            "deployed_content": deployed_content.bracket(start, end, live=live),
            "safety": {"checked": False, "source": None},
        }
        if context is not None:
            meta["stage3_context"] = copy_doc(context)
        if tiers == "regression":
            # T6-2 L2／L3 接線設計 §2.8 EN-3：regression plugin 記自己所在目錄；替身照「載入凍結樹」的形狀寫。
            meta["plugin_root"] = str(self.repo / "regression" / "serialwrap_regression")
        for key in behavior.drop_meta:
            meta.pop(key, None)
        if behavior.meta_patch is not None:
            behavior.meta_patch(meta)
        return meta


def live_record(pid: int, image: Path, *, in_install: bool = True, error: str | None = None,
                sha256: str | None = None) -> dict[str, Any]:
    """``realhw.deployed_content.live_daemon`` 形狀的合成量測。"""
    return {
        "pid": int(pid),
        "image_path": None if error else str(Path(image).resolve()),
        "image_sha256": None if error else (sha256 or sha256_file(Path(image))),
        "in_install": bool(in_install),
        "error": error,
    }


# ---------------------------------------------------------------- runner


class L23Runner(fs.SuitesRunner):
    """``SuitesRunner`` 加上 TestPilot／realhw 引擎替身與監管探測替身；所有呼叫照常記錄在 ``calls``。"""

    def __init__(self, engine: EngineFake, *, git: Any = None) -> None:
        super().__init__(None, git=git)
        self.engine = engine
        self.supervision_mode = "on-demand"
        self.systemd: dict[tuple[str, str], tuple[int, str]] = dict(SYSTEMD_ABSENT)
        self.systemd_default: tuple[int, str] = (1, "")
        self.schtasks: tuple[int, str] = (0, SCHTASKS_ABSENT_CSV)

    def __call__(
        self,
        argv: Sequence[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout: float | None = None,
        cwd: Path | None = None,
        bytes_output: bool = False,
        **options: Any,
    ) -> CmdResult:
        result = super().__call__(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output, **options)
        kind = self.calls[-1]["kind"]
        call_argv = [str(token) for token in argv]
        call_env = dict(env or {})
        if kind == "testpilot":
            return self.engine.testpilot(call_argv, call_env, bytes_output=bytes_output)
        if kind == "realhw":
            return self.engine.realhw(call_argv, call_env, bytes_output=bytes_output)
        if kind == "cli" and "supervision-mode" in call_argv:
            return _cmd(0, self.supervision_mode + "\n", bytes_output=bytes_output)
        if kind == "systemctl":
            scope = "user" if "--user" in call_argv else "system"
            verb = next((token for token in call_argv if token in {"is-enabled", "is-active"}), "")
            rc, stdout = self.systemd.get((scope, verb), self.systemd_default)
            return _cmd(rc, stdout, bytes_output=bytes_output)
        if kind == "schtasks":
            rc, stdout = self.schtasks
            return _cmd(rc, stdout, bytes_output=bytes_output)
        return result

    # -- 查詢

    def of_kind(self, *kinds: str) -> list[dict[str, Any]]:
        return [call for call in self.calls if call["kind"] in kinds]

    def engine_calls(self) -> list[dict[str, Any]]:
        return self.of_kind("testpilot", "realhw")

    def supervisor_calls(self) -> list[dict[str, Any]]:
        return [call for call in self.calls
                if call["kind"] in {"systemctl", "schtasks"}
                or (call["kind"] == "cli" and "supervision-mode" in call["argv"])]

    def acceptance_calls(self) -> list[dict[str, Any]]:
        """observer／winexcl／gate／walscan（``python -m realhw.acceptance.*``）的 run 或 spawn 呼叫。"""
        found: list[dict[str, Any]] = []
        for call in self.calls:
            if str(call["kind"]).startswith(ACCEPTANCE_PREFIX):
                found.append(call)
            elif call["kind"] == "spawn" and any(str(token).startswith(ACCEPTANCE_PREFIX) for token in call["argv"]):
                found.append(call)
        return found


# ---------------------------------------------------------------- 真實程序守門


@contextlib.contextmanager
def no_real_processes() -> Iterator[None]:
    """context 內任何 ``subprocess`` 啟動都丟 ``AssertionError``（adapter 只能經注入的 run／spawn）。"""

    def refuse(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError(f"suite adapter 不得直接啟動子程序：{args[:1]!r}")

    with mock.patch.object(subprocess, "run", refuse), \
            mock.patch.object(subprocess, "Popen", refuse), \
            mock.patch.object(subprocess, "call", refuse), \
            mock.patch.object(subprocess, "check_call", refuse), \
            mock.patch.object(subprocess, "check_output", refuse), \
            mock.patch.object(os, "system", refuse):
        yield


# ---------------------------------------------------------------- 整體環境


def _make_bin(bin_dir: Path) -> None:
    """子程序 PATH 上的 testpilot 替身檔（只供 adapter 以 PATH 解析；``no_real_processes`` 保證不會被執行）。"""
    bin_dir.mkdir(parents=True, exist_ok=True)
    for name in ("testpilot", "testpilot.exe"):
        path = bin_dir / name
        path.write_text("#!/bin/sh\n# 替身：不得被執行\nexit 97\n", encoding="utf-8", newline="\n")
        if os.name != "nt":
            path.chmod(0o755)


@dataclass
class L23AbEnv(fs.AbEnv):
    """``fakes_suites.AbEnv`` 加上替身 home、PATH 與引擎替身。"""

    home: Path | None = None
    bin_dir: Path | None = None
    engine: EngineFake | None = None

    def instance(self, label: str, round: int = 1) -> dut_state.Instance:
        key = (label, round)
        if key not in self._instances:
            side = self.side(label)
            root = self.root / "out" / f"r{round}-{label}"
            report_dir = root / "report"
            report_dir.mkdir(parents=True, exist_ok=False)
            base = {"HOME": str(self.home), "USERPROFILE": str(self.home), "PATH": str(self.bin_dir)}
            env = dut_state.side_env(base, side=label, round=round)
            env.update(dut_state.artifact_env(self.m, side))
            self._instances[key] = dut_state.Instance(side=label, round=round, root=root,
                                                      env=MappingProxyType(dict(env)), report_dir=report_dir)
        return self._instances[key]

    def add_instance_env(self, label: str, values: Mapping[str, str], *, round: int = 1) -> dut_state.Instance:
        """在本側實例環境疊加變數（模擬硬體層 ``fresh_instance`` 另外設定的鍵）。"""
        inst = self.instance(label, round)
        updated = dataclasses.replace(inst, env=MappingProxyType({**inst.env, **values}))
        self._instances[(label, round)] = updated
        return updated

    def run(self, label: str, *, round: int = 1, m: Any = None, clock: Callable[[], float] | None = None,
            probe: Any = None) -> Any:
        """以注入的替身呼叫正式 ``suites.run_side``（期間禁止真實子程序）。"""
        from tools.stage3 import suites

        manifest = self.m if m is None else m
        side = next(item for item in manifest.sides if item.label == label)
        inst = self.instance(label, round)
        with no_real_processes():
            return suites.run_side(
                manifest, side, inst, run=self.runner, spawn=self.runner.spawn, now=lambda: NOW,
                probe=probe if probe is not None else fs.RecordingProbe(),
                clock=clock if clock is not None else (lambda: 0.0),
            )

    def tp_root(self) -> Path:
        assert self.home is not None
        return self.home / "b-log" / "regression-reports"

    def isolated(self, root: Path) -> "L23AbEnv":
        root = Path(root)
        repo = root / "repo"
        source = self.template_repo or self.repo
        shutil.copytree(source, repo, symlinks=True)
        manifest = repo / self.manifest.relative_to(self.repo)
        m = ab_manifest.load_manifest(manifest, repo_root=repo)
        return _assemble(root, repo, manifest, m, a_pid=self.a_daemon_pid, b_pid=self.b_daemon_pid,
                         template_repo=source)


def _assemble(root: Path, repo: Path, manifest: Path, m: Any, *, a_pid: int, b_pid: int,
              template_repo: Path | None) -> L23AbEnv:
    home = root / "home"
    home.mkdir(parents=True, exist_ok=True)
    bin_dir = root / "bin"
    _make_bin(bin_dir)
    engine = EngineFake(repo, pids={"A": a_pid, "B": b_pid})
    git = fs.GitSnapshot(repo, fs.repo_snapshot(repo), contract_revision=m.contract_revision)
    runner = L23Runner(engine, git=git)
    return L23AbEnv(
        root=root,
        repo=repo,
        manifest=manifest,
        m=m,
        runner=runner,
        functest=None,  # type: ignore[arg-type]  # L2／L3 不使用 func-test 替身
        a_daemon_pid=a_pid,
        b_daemon_pid=b_pid,
        denominator="full",
        tool_revision=git.tool_revision,
        template_repo=template_repo or repo,
        home=home,
        bin_dir=bin_dir,
        engine=engine,
    )


def build_env(
    root: Path,
    *,
    layer: str,
    a_pid: int = 4101,
    b_pid: int = 4202,
    acceptance_state: str = "current",
    denominator: str = "full",
    **overrides: Any,
) -> L23AbEnv:
    """``fakes_suites.ab_env(layer="l2"|"l3")`` 的註冊實作；``platform`` 以關鍵字覆寫，其餘為 dotted key。"""
    if denominator != "full":
        raise ValueError("5B-3 替身只支援完整分母（產品碼不得有縮小分母的路徑）")
    root = Path(root)
    repo = root / "repo"
    platform = overrides.pop("platform", "linux")
    path, m = l23_manifest(repo, layer=layer, platform=platform, acceptance_state=acceptance_state, **overrides)
    return _assemble(root, repo, path, m, a_pid=a_pid, b_pid=b_pid, template_repo=repo)


@contextlib.contextmanager
def registered() -> Iterator[None]:
    """只在 context 內讓 ``fakes_suites.ab_env`` 接受 l2／l3（U10 註冊）。"""
    with fs.layer_env_builder("l2", build_env), fs.layer_env_builder("l3", build_env):
        yield


def read_json(path: Path) -> Any:
    return json.loads(Path(path).read_text(encoding="utf-8"))


__all__ = [
    "BENCH_LOCK",
    "CONTEXT_ENV",
    "EngineBehavior",
    "EngineFake",
    "FULL_TIER",
    "L23AbEnv",
    "L23Runner",
    "L2_TEMPLATE_DOC",
    "L3_TEMPLATE_DOC",
    "LINUX_ENDPOINT",
    "NOW",
    "SCHTASKS_ABSENT_CSV",
    "SCHTASKS_PRESENT_CSV",
    "SYSTEMD_ABSENT",
    "TESTBED_ENV",
    "WINDOWS_ENDPOINT",
    "build_env",
    "copy_doc",
    "destructive_cases",
    "example_testbed_keys",
    "freeze_disposition",
    "l23_manifest",
    "live_record",
    "no_real_processes",
    "non_destructive_cases",
    "read_json",
    "realhw_tier_ids",
    "registered",
    "with_suite",
    "with_template",
    "write_template",
]
