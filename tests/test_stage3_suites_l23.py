"""P9-T5B 子 PR 5B-3：L2（TestPilot regression）與 L3（realhw）suite adapter 的替身驅動紅燈測試。

依據 design-5b3-t16a §3.1～§3.3（L23-*、L2-*、L3-*）、§5.2 情況表 SL 列，以及 §12 定稿後裁定（C-33）；
Stage 3 處置表機制設計 r4 §6.2 改寫 L23-5：daemon implementation 改由共用分類器 ``daemon_identity.classify`` 判定，
兩側都依本側 manifest 宣告比對（C-23 擴充參數、C-34）。
- 每個測試都經正式的 ``tools.stage3.suites.run_side``（或在 C-05 直接呼叫 adapter），引擎、監管探測與
  CLI 一律由 ``fakes_suites_l23`` 的替身回應；``no_real_processes`` 確保不會真的執行 testpilot、realhw、
  systemctl、schtasks 或 git。
- ``fakes_suites.ab_env(layer="l2"|"l3")`` 只在本檔 autouse fixture 的註冊 context 內可用（U10）。
- 規則中寫死的受控字串照設計斷言；設計未寫死的字串不猜，只斷言狀態、呼叫次數與 ``endpoints.json``。

D-PR1b（檔尾一節）：L2／L3 adapter 依凍結處置表選案（Stage 3 機制設計 r4 DP-6、DP-10 與 T-15a），
L3 本側集合小於 tier 選案時依 tier 順序逐案 ``--only``（擁有者 2026-12-19 裁決 (a)）。

T6-2 L2／L3 接線（檔尾最後一節）：情況表 A-1、A-2（EN-1 systemctl 判讀）與 A-4（EN-4 複製報告）。

本檔為 core_portable：Linux 與 Windows CI 都會執行；只用替身與暫存檔。
"""
from __future__ import annotations

import copy
import dataclasses
import hashlib
import importlib
import json
import os
import re
import shutil
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

import pytest
import yaml

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_disposition as fd
import fakes_suites as fs
import fakes_suites_l23 as f23
from tools.stage3 import ab_diff, ab_manifest, daemon_identity, disposition, required_cases
from tools.stage3.ab_verdict import compare_l2_reports

# 平台 marker 放在各函式（T6-2 L2／L3 接線 PR A2 在本檔加入 posix_only 節點；稽核禁止模組層與函式層混用）。
pytestmark = [pytest.mark.memory_only]

REG_PLAIN = "f1-limits-queryable"
REG_PLAIN_2 = "f1-near-limit-no-logout"
REG_PLAIN_3 = "f1-newline-rejected"
REG_DESTRUCTIVE = "pt-quiet-ready"
REALHW_SINGLE = "p0-doctor"
REALHW_SUBSET = ("p0-cmd-async", "p0-doctor", "p0-selftest")
RETENTION_CODE = "HARNESS_FAILURE_RETENTION_UNVERIFIED"
EXIT_IDS = {"l2": "S3-L2-FULL-AB-LINUX", "l3": "S3-L3-P0P1-REMOTE-LINUX"}
RUNNER_NAME = {"l2": "regression", "l3": "realhw"}
REPORT_SUBDIR = {"l2": "testpilot", "l3": "realhw"}
SINGLE_CASE = {"l2": REG_PLAIN, "l3": REALHW_SINGLE}


@pytest.fixture(autouse=True)
def _l23_fakes_registered():
    """本檔期間把 l2／l3 接進 ``fakes_suites.ab_env``；離開即還原（不影響 test_stage3_suites.py 的未註冊斷言）。"""
    with f23.registered():
        yield


# ---------------------------------------------------------------- 共用工具


def _suites() -> Any:
    return importlib.import_module("tools.stage3.suites")


def _adapter(layer: str) -> Any:
    name = "l2_regression" if layer == "l2" else "l3_realhw"
    return importlib.import_module(f"tools.stage3.suites.{name}")


def _env(tmp_path: Path, layer: str, *, name: str = "env", **overrides: Any) -> f23.L23AbEnv:
    env = fs.ab_env(tmp_path / name, layer=layer, **overrides)
    assert isinstance(env, f23.L23AbEnv)
    return env


def _single(tmp_path: Path, layer: str, **overrides: Any) -> f23.L23AbEnv:
    return _env(tmp_path, layer, case_ids=[SINGLE_CASE[layer]], **overrides)


def _verify(env: f23.L23AbEnv, label: str, run: Any, m: Any = None) -> list[str]:
    manifest = env.m if m is None else m
    side = next(item for item in manifest.sides if item.label == label)
    return _suites().verify_run_identity(manifest, side, run, expected_trees=env.expected_trees(label))


def _endpoints(run: Any) -> dict[str, Any]:
    return json.loads((Path(run.report_dir) / "endpoints.json").read_text(encoding="utf-8"))


def _has(run: Any, text: str) -> bool:
    return any(text in note for note in run.notes)


def _assert_dispatched(run: Any, m: Any) -> None:
    """L23-1／L23-9：失敗必須來自 adapter 本身而不是尚未交付的分派；``endpoints.json`` 列出 ``m.endpoint``。"""
    runner_name = RUNNER_NAME[m.layer]
    assert not any(note.startswith(f"unsupported runner: {runner_name}") for note in run.notes), run.notes
    document = _endpoints(run)
    assert document["endpoints"] == [m.endpoint]
    assert document["device_paths"] == []
    assert document["lock_paths"] == []


def _rows(run: Any) -> list[dict[str, Any]]:
    rows = run.identity.get("runs") if isinstance(run.identity, dict) else None
    return list(rows or [])


def _testpilot_calls(env: f23.L23AbEnv) -> list[dict[str, Any]]:
    return env.runner.of_kind("testpilot")


def _realhw_calls(env: f23.L23AbEnv) -> list[dict[str, Any]]:
    return env.runner.of_kind("realhw")


def _template_doc(layer: str) -> dict[str, Any]:
    return f23.copy_doc(f23.L2_TEMPLATE_DOC if layer == "l2" else f23.L3_TEMPLATE_DOC)


def _launcher(side: Any) -> Path:
    return Path(side.bundle_dir) / side.manifest_doc["components"]["daemon"]["launcher"]["path"]


def _rc_note(run: Any, rc: int) -> bool:
    return any(re.search(rf"\brc\b\s*[=:]?\s*{rc}\b", note) for note in run.notes)


# ---------------------------------------------------------------- L2 報告目錄、testbed 與選案


@pytest.mark.core_portable
def test_l2_copies_new_tp_dir(tmp_path):
    """C-01（L2-3、L23-7）：只複製新出現的 tp-*；副本位元組相同、證據子目錄也在；另寫 regression-run.json。"""
    env = _single(tmp_path, "l2")
    stale = env.tp_root() / "tp-0"
    stale.mkdir(parents=True)
    (stale / "report.json").write_text('{"stale": true}\n', encoding="utf-8")
    (stale / "stale-marker.txt").write_text("前一次執行\n", encoding="utf-8")

    run = env.run("B")

    assert run.status == "PASS", run.notes
    assert len(env.engine.invocations) == 1
    tp_dirs = env.engine.invocations[0]["tp_dirs"]
    assert len(tp_dirs) == 1
    source = tp_dirs[0]
    copied = Path(run.report_dir) / "testpilot"
    assert (copied / "report.json").read_bytes() == (source / "report.json").read_bytes()
    assert (copied / REG_PLAIN / "evidence.log").read_bytes() == (source / REG_PLAIN / "evidence.log").read_bytes()
    assert not (copied / "stale-marker.txt").exists()
    assert not (copied / "tp-0").exists()
    assert (stale / "stale-marker.txt").is_file()

    record_path = Path(run.report_dir) / "regression-run.json"
    text = record_path.read_text(encoding="utf-8")
    json.loads(text)
    assert f23.TESTBED_ENV in text and f23.CONTEXT_ENV in text
    # 只記 env 鍵名、不記值：本側 A/B label 只出現在 env 值裡。
    assert env.instance("B").env["SERIALWRAP_AB_LABEL"] not in text
    assert run.identity.get("report_path") == "testpilot/report.json"
    assert run.identity.get("explicit_endpoint") == env.m.endpoint
    assert run.identity.get("daemon_status_version") == "1.0.0"


@pytest.mark.core_portable
@pytest.mark.parametrize("tp_dirs", [2, 0], ids=["two_new", "none_new"])
def test_l2_ambiguous_tp_dir(tmp_path, tp_dirs):
    """C-02（L2-3）：新出現的 tp-* 不是恰好一個 → INFRA，notes 含 ``testpilot report dir ambiguous``。"""
    env = _single(tmp_path, "l2")
    env.engine.set(tp_dirs=tp_dirs)

    run = env.run("B")

    assert len(_testpilot_calls(env)) == 1
    assert run.status == "INFRA_ERROR"
    assert _has(run, "testpilot report dir ambiguous"), run.notes
    assert not (Path(run.report_dir) / "testpilot" / "report.json").exists()
    _assert_dispatched(run, env.m)


@pytest.mark.core_portable
def test_l2_testbed_pins_side_exe(tmp_path):
    """C-03（L2-1）：testbed 只覆寫 ``serialwrap_exe``；其他鍵與模板深度相等，``bench_lock_path`` 原值不變。"""
    assert f23.example_testbed_keys() <= set(f23.L2_TEMPLATE_DOC)  # 替身自檢：模板含全部範例鍵
    env = _single(tmp_path, "l2")
    side = env.side("B")

    run = env.run("B")

    path = Path(env.instance("B").root) / "testbed.yaml"
    assert path.is_file(), run.notes
    written = yaml.safe_load(path.read_text(encoding="utf-8"))
    expected = _template_doc("l2")
    expected["serialwrap_exe"] = str(side.cli_exe)
    assert written == expected
    assert written["bench_lock_path"] == f23.BENCH_LOCK


@pytest.mark.core_portable
def test_l2_testbed_by_env_not_plugin_dir(tmp_path):
    """C-04（L2-2）：testbed 以 ``SW_STAGE3_TESTBED`` 傳遞且位於 ``inst.root`` 下；不用 ``--testbed``、不寫 plugin 目錄、不改 ``inst.env``。"""
    env = _single(tmp_path, "l2")
    inst = env.instance("B")
    env_before = dict(inst.env)
    plugin_dir = env.repo / "regression" / "serialwrap_regression"
    files_before = sorted(path.relative_to(plugin_dir).as_posix() for path in plugin_dir.rglob("*"))

    env.run("B")

    calls = _testpilot_calls(env)
    assert len(calls) == 1
    child_env = calls[0]["env"]
    testbed = Path(child_env[f23.TESTBED_ENV])
    assert testbed.is_absolute()
    testbed.resolve().relative_to(Path(inst.root).resolve())
    assert testbed.is_file()
    assert child_env.get(f23.CONTEXT_ENV)
    argv = calls[0]["argv"]
    assert "--testbed" not in argv and not any(str(token).startswith("--testbed=") for token in argv)
    assert sorted(path.relative_to(plugin_dir).as_posix() for path in plugin_dir.rglob("*")) == files_before
    assert dict(inst.env) == env_before
    assert f23.TESTBED_ENV not in inst.env and f23.CONTEXT_ENV not in inst.env


@pytest.mark.core_portable
@pytest.mark.parametrize("mode", ["subset", "empty"])
def test_l2_case_selection_exact(tmp_path, mode):
    """C-05（L2-4）：argv 依 ``m.case_ids`` 順序恰含每案一組 ``--case <id>``；子集為空時不呼叫 testpilot。"""
    if mode == "subset":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_PLAIN_2, REG_PLAIN_3])
        run = env.run("B")
        calls = _testpilot_calls(env)
        assert len(calls) == 1, run.notes
        argv = calls[0]["argv"]
        assert Path(argv[0]).name.lower() in {"testpilot", "testpilot.exe"}  # Windows 依 PATHEXT 得到 .EXE
        assert Path(argv[0]).parent.resolve() == Path(env.bin_dir).resolve()  # 以子程序 env 的 PATH 解析
        expected = ["run", "serialwrap_regression"]
        for case_id in env.m.case_ids:
            expected.extend(["--case", case_id])
        assert argv[1:] == expected
        assert len(env.m.case_ids) == 3
        return

    env = _single(tmp_path, "l2")
    adapter = _adapter("l2")
    side = env.side("B")
    with f23.no_real_processes():
        adapter.run(env.m, side, env.instance("B"), run=env.runner, spawn=env.runner.spawn, now=lambda: f23.NOW,
                    probe=fs.RecordingProbe(), case_ids=(), not_before=None, clock=lambda: 0.0, started_at=0.0)
    assert _testpilot_calls(env) == []


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["auth_missing", "forbidden_but_selected", "not_bool"])
def test_l2_destructive_flag_vs_authorization(tmp_path, variant):
    """C-06（L2-1）：testbed 的 ``allow_destructive`` 與授權、選案不一致時在引擎前 INFRA。"""
    if variant == "auth_missing":
        env = _single(tmp_path, "l2")
        m = dataclasses.replace(env.m, authorization=ab_manifest.Authorization(
            allow_destructive=False, decision_ref=None, boards=()))
        expected_note = "testbed allows destructive cases without authorization"
    elif variant == "forbidden_but_selected":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_DESTRUCTIVE])
        assert f23.destructive_cases(env.repo, env.m.case_ids) == [REG_DESTRUCTIVE]
        doc = _template_doc("l2")
        doc["allow_destructive"] = False
        m = f23.with_template(env.m, doc)
        expected_note = "destructive cases selected but testbed forbids them"
    else:
        env = _single(tmp_path, "l2")
        doc = _template_doc("l2")
        doc["allow_destructive"] = "yes"
        m = f23.with_template(env.m, doc)
        expected_note = "allow_destructive"

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert env.runner.engine_calls() == []
    assert _has(run, expected_note), run.notes
    _assert_dispatched(run, m)


_PRECHECK_DEFECTS = ("boards_mismatch", "bench_lock_empty", "sha_mismatch", "extra_args")
# 設計寫死的受控字串（L2-1、L23-2 範例；L3-4 的 bench lock 同 L2-1）；其餘未寫死者不斷言字串。
_PRECHECK_NOTES = {
    ("boards_mismatch", "l2"): "testbed boards differ from dut boards",
    ("bench_lock_empty", "l2"): "bench lock path not configured",
    ("bench_lock_empty", "l3"): "bench lock path not configured",
    ("sha_mismatch", "l2"): "l2 testbed template sha256 differs from the frozen value",
}


@pytest.mark.core_portable
@pytest.mark.parametrize(("defect", "layer"),
                         [(defect, layer) for defect in _PRECHECK_DEFECTS for layer in ("l2", "l3")],
                         ids=[f"{defect}-{layer}" for defect in _PRECHECK_DEFECTS for layer in ("l2", "l3")])
def test_l23_template_prechecks(tmp_path, defect, layer):
    """C-07（L23-2、L2-1、L3-4）：模板與 extra_args 的執行前檢查；引擎與監管探測皆未呼叫，``endpoints.json`` 仍寫出。"""
    env = _env(tmp_path, layer)
    m = env.m
    if defect == "boards_mismatch":
        doc = _template_doc(layer)
        doc["boards"] = doc["boards"][:1]
        m = f23.with_template(m, doc)
    elif defect == "bench_lock_empty":
        doc = _template_doc(layer)
        doc["bench_lock_path"] = ""
        m = f23.with_template(m, doc)
    elif defect == "sha_mismatch":
        frozen = m.suite.testbed_template if layer == "l2" else m.suite.realhw_config_template
        path = Path(m.repo_root) / frozen.path
        path.write_bytes(path.read_bytes() + b"\n")
    else:
        m = f23.with_suite(m, extra_args=("--verbose",))

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert env.runner.engine_calls() == []
    assert env.runner.supervisor_calls() == []
    assert (Path(run.report_dir) / "endpoints.json").is_file()
    expected = _PRECHECK_NOTES.get((defect, layer))
    if expected is not None:
        assert _has(run, expected), run.notes
    _assert_dispatched(run, m)


# ---------------------------------------------------------------- L2／L3 報告判讀


@pytest.mark.core_portable
def test_l23_unrequested_case_in_report(tmp_path):
    """C-08（L23-8）：報告出現未要求的案例 id → INFRA，notes 含 ``report contains unrequested case``。"""
    env = _single(tmp_path, "l2")
    env.engine.set(extra_ids=(REG_PLAIN_2,))

    run = env.run("B")

    assert len(_testpilot_calls(env)) == 1
    assert run.status == "INFRA_ERROR"
    assert _has(run, "report contains unrequested case"), run.notes
    _assert_dispatched(run, env.m)


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["rc1_no_report", "rc1_with_report"])
def test_l2_rc_handling(tmp_path, variant):
    """C-09（L23-8）：TestPilot rc≠0 而沒有報告 → INFRA；有報告 → 依報告判定，並在 notes 記 rc。"""
    env = _single(tmp_path, "l2")
    if variant == "rc1_no_report":
        env.engine.set(rc=1, tp_dirs=0)
    else:
        env.engine.set(rc=1, verdicts={REG_PLAIN: "FAIL"})

    run = env.run("B")

    assert len(_testpilot_calls(env)) == 1
    if variant == "rc1_no_report":
        assert run.status == "INFRA_ERROR"
        assert _rows(run) == []
    else:
        assert run.status == "FAIL", run.notes
        assert _rc_note(run, 1), run.notes
        assert len(_rows(run)) == 1
    _assert_dispatched(run, env.m)


@pytest.mark.core_portable
@pytest.mark.parametrize("tier", ["longrun", "p0,longrun"], ids=["longrun", "p0_longrun"])
def test_l3_longrun_tier_rejected(tmp_path, tier):
    """C-10（L3-1、裁決第 9 項）：tier 含 longrun → INFRA；監管探測、observer、winexcl、realhw、gate 皆未呼叫。"""
    env = _env(tmp_path, "l3")
    m = f23.with_suite(env.m, tier=tier)

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert _has(run, "longrun tier not supported (OD-113)"), run.notes
    assert env.runner.supervisor_calls() == []
    assert env.runner.acceptance_calls() == []
    assert _realhw_calls(env) == []
    assert [call for call in env.runner.calls if call["kind"] == "spawn"] == []
    _assert_dispatched(run, m)


@pytest.mark.core_portable
def test_l3_unknown_tier_rejected(tmp_path):
    """C-11（L3-1）：tier 含 p0／p1／remote 以外的名稱 → INFRA ``unknown realhw tier``，realhw 未呼叫。"""
    env = _env(tmp_path, "l3")
    m = f23.with_suite(env.m, tier="p0,p9")

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert _has(run, "unknown realhw tier"), run.notes
    assert _realhw_calls(env) == []
    _assert_dispatched(run, m)


@pytest.mark.core_portable
@pytest.mark.parametrize("mode", ["subset", "single"])
def test_l3_tier_selection_equals_frozen_set(tmp_path, mode):
    """C-12（L3-2）：tier 選案須與凍結集合精確相等；只有一案時改用 ``--only``。"""
    if mode == "subset":
        env = _env(tmp_path, "l3", case_ids=list(REALHW_SUBSET))
        assert set(REALHW_SUBSET) < set(f23.realhw_tier_ids(env.m.suite.tier))
        run = env.run("B")
        assert run.status == "INFRA_ERROR"
        assert _has(run, "realhw tier selection differs from the frozen case set"), run.notes
        assert _realhw_calls(env) == []
        _assert_dispatched(run, env.m)
        return

    env = _single(tmp_path, "l3")
    run = env.run("B")
    calls = _realhw_calls(env)
    assert len(calls) == 1, run.notes
    argv = calls[0]["argv"]
    index = argv.index("--only")
    assert argv[index + 1] == REALHW_SINGLE
    assert "--tier" not in argv and not any(str(token).startswith("--tier=") for token in argv)
    assert run.status == "PASS", run.notes


# serialwrap 根層選項（crates/sw-cli/src/cli_spec.rs 的 root_spec）：帶值者會吃掉下一個 token，
# 不帶值者只佔自己；根層 parser 開了 allow_abbrev，所以唯一前綴也會被解析成對應選項。
_ROOT_VALUE_OPTIONS = ("--socket", "--endpoint", "--bench", "--timeout", "--retries")
_ROOT_FLAG_OPTIONS = ("--help", "--version", "--verbose")
# 會連 daemon 的 CLI 群組（cli_spec.rs GROUP_ORDER 中走 RPC 者；doctor 會探測 daemon endpoint）。
# remote／connect／benches／supervision-mode／service／setup／profile／skill 不經本側 daemon RPC。
_RPC_GROUPS = frozenset({"daemon", "device", "session", "alias", "cmd", "stream", "log", "file", "wal", "mcu",
                         "event", "doctor"})


def _root_option(name: str) -> str | None:
    """把根層長選項（含 allow_abbrev 唯一前綴）解析成正式名稱；不認得或有歧義時回 None。"""
    if not name.startswith("--") or len(name) <= 2:
        return None
    known = _ROOT_VALUE_OPTIONS + _ROOT_FLAG_OPTIONS
    if name in known:
        return name
    matches = [option for option in known if option.startswith(name)]
    return matches[0] if len(matches) == 1 else None


def _split_root_options(argv: Any) -> tuple[dict[str, list[str]], list[str]]:
    """拆出 ``argv[1:]`` 子命令之前的根層選項值，回傳（選項 → 依序出現的值、子命令起的其餘 token）。

    帶值選項一併消耗其值（含 ``--opt=value`` 形式），所以 ``--endpoint /x daemon status`` 的子命令是
    ``daemon`` 而不是 ``/x``。遇到第一個非選項 token 即停；子命令之後的 ``--endpoint`` 不是根層選項，
    不收集（``cli_spec.rs`` 只在根層定義 ``--endpoint``／``--socket``）。
    """
    tokens = [str(token) for token in list(argv)[1:]]
    values: dict[str, list[str]] = {}
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "--":
            index += 1
            break
        if not token.startswith("-") or token == "-":
            break
        name, has_inline, inline = token.partition("=")
        option = _root_option(name)
        if option in _ROOT_VALUE_OPTIONS:
            if has_inline:
                values.setdefault(option, []).append(inline)
                index += 1
            else:
                values.setdefault(option, []).append(tokens[index + 1] if index + 1 < len(tokens) else "")
                index += 2
            continue
        index += 1
    return values, tokens[index:]


def _assert_rpc_calls_use_endpoint(calls: Any, endpoint: str) -> None:
    """C-13 判定：每個 RPC 類 serialwrap 呼叫在子命令之前恰有一個根層 ``--endpoint``，且其值等於 ``endpoint``。

    argparse 對重複選項取最後一個值，所以要求恰好一個值，避免「前一個對、後一個錯」被放行。
    """
    for call in calls:
        argv = [str(token) for token in call["argv"]]
        if not argv or f23.L23Runner._classify(argv)[0] != "cli":
            continue
        values, rest = _split_root_options(argv)
        if not rest or rest[0] not in _RPC_GROUPS:
            continue
        assert values.get("--endpoint") == [endpoint], argv


@pytest.mark.core_portable
def test_l3_explicit_endpoint_everywhere(tmp_path):
    """C-13（L3-4、P-5，adapter 端）：realhw config 帶 ``endpoint=m.endpoint``；adapter 的 RPC 類 CLI 呼叫都帶 ``--endpoint``。"""
    env = _single(tmp_path, "l3")
    side = env.side("B")
    endpoint = env.m.endpoint
    exe = str(side.cli_exe)

    # 判定本身的對照（不經 adapter）：缺 endpoint、錯 endpoint 必須被拒；正確 endpoint 與非 RPC 呼叫放行。
    wrong = endpoint + ".WRONG"
    rejected = [
        [exe, "daemon", "status"],
        [exe, "--endpoint", wrong, "daemon", "status"],
        [exe, f"--endpoint={wrong}", "session", "list"],
        [exe, "--endp", wrong, "daemon", "status"],
        [exe, "--endpoint", endpoint, "--endpoint", wrong, "daemon", "status"],
        [exe, "--timeout", "5", "daemon", "status"],
        [exe, "--socket", endpoint, "daemon", "status"],
        [exe, "daemon", "status", "--endpoint", endpoint],
        [exe, "-v", "--retries", "2", "cmd", "submit", "--selector", "COM0"],
    ]
    for argv in rejected:
        with pytest.raises(AssertionError):
            _assert_rpc_calls_use_endpoint([{"argv": argv}], endpoint)
    _assert_rpc_calls_use_endpoint([
        {"argv": [exe, "--endpoint", endpoint, "daemon", "status"]},
        {"argv": [exe, "-v", f"--endpoint={endpoint}", "--timeout", "5", "session", "list"]},
        {"argv": [exe, "supervision-mode"]},
    ], endpoint)

    run = env.run("B")

    assert len(_realhw_calls(env)) == 1, run.notes
    config = f23.read_json(Path(env.instance("B").root) / "realhw-config.json")
    assert config["endpoint"] == endpoint
    assert config["serialwrap_exe"] == exe
    _assert_rpc_calls_use_endpoint(env.runner.of_kind("cli", "spawn"), endpoint)
    assert run.identity.get("explicit_endpoint") == endpoint


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["mode_systemd_user", "user_enabled", "system_disabled", "system_query_error",
                                     "win_task_present"])
def test_l3_supervisor_present_refused(tmp_path, variant):
    """C-14（L3-3、裁決第 7 項）：有已註冊監管或無法確認 → notes 以 HARNESS_FAILURE_RETENTION_UNVERIFIED 開頭，realhw 未呼叫。"""
    platform = "windows" if variant == "win_task_present" else "linux"
    env = _single(tmp_path, "l3", platform=platform)
    if variant == "mode_systemd_user":
        env.runner.supervision_mode = "systemd-user"
    elif variant == "user_enabled":
        env.runner.systemd[("user", "is-enabled")] = (0, "enabled\n")
        env.runner.systemd[("user", "is-active")] = (0, "active\n")
    elif variant == "system_disabled":
        env.runner.systemd[("system", "is-enabled")] = (1, "disabled\n")
    elif variant == "system_query_error":
        env.runner.systemd[("system", "is-enabled")] = (1, "")
        env.runner.systemd[("system", "is-active")] = (1, "")
    else:
        env.runner.schtasks = (0, f23.SCHTASKS_PRESENT_CSV)

    run = env.run("B")

    assert run.status == "INFRA_ERROR"
    assert any(note.startswith(RETENTION_CODE) for note in run.notes), run.notes
    assert _realhw_calls(env) == []
    assert len(env.runner.supervisor_calls()) >= 1
    for call in env.runner.calls:
        argv = [str(token) for token in call["argv"]]
        assert not any(argv[index:index + 2] == ["service", "status"] for index in range(len(argv))), argv
    _assert_dispatched(run, env.m)


@pytest.mark.core_portable
def test_l3_supervisor_absent_proceeds(tmp_path):
    """C-15（L3-3）：on-demand 且兩個 systemd scope 都是 not-found／inactive → realhw 呼叫一次、``supervisor_absent``。"""
    env = _single(tmp_path, "l3")

    run = env.run("B")

    assert len(_realhw_calls(env)) == 1, run.notes
    assert run.identity.get("supervisor_absent") is True
    mode_calls = [call for call in env.runner.of_kind("cli") if "supervision-mode" in call["argv"]]
    assert len(mode_calls) == 1
    systemctl = env.runner.of_kind("systemctl")
    assert any("--user" in call["argv"] for call in systemctl)
    assert any("--user" not in call["argv"] for call in systemctl)
    assert run.status == "PASS", run.notes


@pytest.mark.core_portable
def test_l3_uart_kind_must_be_native(tmp_path):
    """C-16（L3-4）：config 模板 ``uart_kind: pty-fake`` → INFRA，realhw 未呼叫。"""
    env = _single(tmp_path, "l3")
    doc = _template_doc("l3")
    doc["uart_kind"] = "pty-fake"
    m = f23.with_template(env.m, doc)

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert _realhw_calls(env) == []
    _assert_dispatched(run, m)


@pytest.mark.core_portable
def test_l3_p0p1_tier_skips_gate(tmp_path):
    """C-17（L3-5、plan）：``tier="p0,p1,remote"`` 以 tier 執行一次 realhw；沒有 observer、gate、winexcl、WAL 複製。"""
    env = _env(tmp_path, "l3")
    assert env.m.suite.tier == f23.FULL_TIER
    inst = env.instance("B")

    run = env.run("B")

    calls = _realhw_calls(env)
    assert len(calls) == 1, run.notes
    argv = calls[0]["argv"]
    assert argv[0] == sys.executable and argv[1:3] == ["-m", "realhw"]
    assert argv[argv.index("--tier") + 1] == f23.FULL_TIER
    assert Path(argv[argv.index("--config") + 1]) == Path(inst.root) / "realhw-config.json"
    assert Path(argv[argv.index("--report-dir") + 1]).resolve() == (Path(inst.report_dir) / "realhw").resolve()
    assert calls[0]["cwd"] is not None and Path(calls[0]["cwd"]).resolve() == Path(env.m.repo_root).resolve()
    assert env.runner.acceptance_calls() == []
    assert [call for call in env.runner.calls if call["kind"] == "spawn"] == []
    assert not (Path(run.report_dir) / "wal").exists()
    assert run.status == "PASS", run.notes


@pytest.mark.core_portable
def test_l3_preflight_refused_rc2_is_infra(tmp_path):
    """C-18（L23-8）：realhw rc 2（preflight 拒跑，``results: []``）→ INFRA，notes 含 ``realhw preflight refused``。"""
    env = _single(tmp_path, "l3")
    env.engine.set(rc=2, results_override=[])

    run = env.run("B")

    assert len(_realhw_calls(env)) == 1
    assert run.status == "INFRA_ERROR"
    assert _has(run, "realhw preflight refused"), run.notes
    _assert_dispatched(run, env.m)


# ---------------------------------------------------------------- 身分列與 verify_run_identity


@pytest.mark.core_portable
def test_l3_unpinned_cli_mismatch(tmp_path):
    """C-19（L23-4）：``meta.cli_identity.pinned=false`` → ``verify_run_identity`` 含 ``cli not pinned``。"""
    env = _single(tmp_path, "l3")
    env.engine.set(meta_patch=lambda meta: meta["cli_identity"].__setitem__("pinned", False))

    run = env.run("B")

    assert len(_rows(run)) == 1, run.notes
    assert _rows(run)[0]["cli_identity"]["pinned"] is False
    assert "cli not pinned" in _verify(env, "B", run)


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_suite_deployed_tree_sideload_detected(tmp_path, layer):
    """C-20（plan:1958）：替身 activate 把 B 複製到 ``inst.root/versions/v`` 並加寫旁載檔 → 只有 ``deployed tree mismatch``。"""
    env = _single(tmp_path, layer)
    side = env.side("B")
    installed = fs.sideloaded_install(side, Path(env.instance("B").root) / "versions" / "v")
    env.engine.set(deployed=installed)

    run = env.run("B")

    assert len(_rows(run)) == 1, run.notes
    assert _verify(env, "B", run) == ["deployed tree mismatch"]


def _unmeasured_start(meta: dict[str, Any]) -> None:
    meta["deployed_content"]["start"]["error"] = "unresolved"


def _missing_end(meta: dict[str, Any]) -> None:
    meta["deployed_content"]["end"] = None


def _changed_tree(meta: dict[str, Any]) -> None:
    meta["deployed_content"]["end"]["bundle_tree_sha256"] = "0" * 64


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_suite_deployed_content_missing_or_unstable(tmp_path, layer):
    """C-21（plan）：deployed_content 缺漏、量測錯誤、缺終點 → unmeasured；起訖 tree 不同 → changed during suite。"""
    env = _single(tmp_path, layer)
    scenarios = [
        (dict(drop_meta=("deployed_content",)), "deployed content unmeasured"),
        (dict(meta_patch=_unmeasured_start), "deployed content unmeasured"),
        (dict(meta_patch=_missing_end), "deployed content unmeasured"),
        (dict(meta_patch=_changed_tree), "deployed content changed during suite"),
    ]
    last = None
    for round_, (behavior, expected) in enumerate(scenarios, start=1):
        env.engine.behavior = f23.EngineBehavior(**behavior)
        run = env.run("B", round=round_)
        assert len(_rows(run)) == 1, (expected, run.notes)
        assert expected in _verify(env, "B", run), expected
        last = run
    with pytest.raises(TypeError):
        _suites().verify_run_identity(env.m, env.side("B"), last)


def _drop_daemon_sha(meta: dict[str, Any]) -> None:
    meta["deployed_content"]["start"]["daemon_sha256"] = None


@pytest.mark.core_portable
def test_l23_identity_never_backfilled(tmp_path):
    """C-22（L23-4）：meta 缺 cli_identity、daemon_sha256、stage3_context 時不得以 manifest 回填（L2、L3 各一次）。"""
    for layer in ("l2", "l3"):
        env = _single(tmp_path, layer, name=f"env-{layer}")
        env.engine.set(drop_meta=("cli_identity", "stage3_context"), meta_patch=_drop_daemon_sha)

        run = env.run("B")

        rows = _rows(run)
        assert len(rows) == 1, (layer, run.notes)
        row = rows[0]
        assert row["artifacts"]["cli"]["sha256"] is None, layer
        assert row["artifacts"]["daemon"]["sha256"] is None, layer
        assert row.get("cli_identity") is None, layer
        assert row.get("stage3_context") is None, layer
        violations = _verify(env, "B", run)
        for expected in ("cli sha256 mismatch", "daemon sha256 mismatch", "run context missing"):
            assert expected in violations, (layer, violations)


# ---------------------------------------------------------------- 共用分類器（§6.2 L23-5 改寫）

PYTHON_OK = ("python", None)
RUST_OK = ("rust", None)
IMAGE_NOT_ENTRY = (None, "image_not_entry")
NOT_IN_INSTALL = (None, "not_in_install")
ARGV_NOT_ENTRY = (None, "argv_not_entry")
A_PID = 4101  # 替身引擎 A 側預設 daemon pid（f23.build_env 的 a_pid）
B_PID = 4202


def _live(pid: int, image: Path, *, argv: Sequence[Any] | None, in_install: bool = True) -> dict[str, Any]:
    """``realhw.deployed_content.live_daemon`` 形狀的合成量測，含 D-PR0 新增的 ``argv`` 欄位。

    ``f23.live_record`` 不帶 ``argv``；image 取 realpath、SHA 取檔案實際內容（與真量測相同）。
    """
    record = f23.live_record(pid, image, in_install=in_install)
    record["argv"] = None if argv is None else [str(token) for token in argv]
    return record


def _a_entry(env: f23.L23AbEnv) -> tuple[Path, list[str]]:
    """A 包 runtime 的 realpath，以及符合 A manifest ``entry`` 的 argv。

    ``argv[0]`` 為 runtime；``entry[1:]`` 中結尾為 ``.py`` 的項目換成 A 包內該檔的絕對 realpath（分類器只解析絕對路徑）。
    """
    side = env.side("A")
    bundle = Path(side.bundle_dir)
    daemon = side.manifest_doc["components"]["daemon"]
    runtime = (bundle / daemon["runtime"]["path"]).resolve()
    entry = [str(item) for item in daemon["entry"]]
    argv = [str(runtime)] + [str((bundle / item).resolve()) if item.endswith(".py") else item for item in entry[1:]]
    return runtime, argv


def _a_entry_live(env: f23.L23AbEnv) -> list[dict[str, Any]]:
    """A 側起訖兩筆合格量測：image 為 A 包 runtime、argv 符合 A entry（分類器得 python）。"""
    runtime, argv = _a_entry(env)
    return [_live(A_PID, runtime, argv=argv), _live(A_PID, runtime, argv=argv)]


def _expected_classification(env: f23.L23AbEnv, label: str,
                             pairs: Sequence[tuple[dict[str, Any], tuple[str | None, str | None]]]
                             ) -> list[tuple[dict[str, Any], tuple[str | None, str | None]]]:
    """替身自檢：先以真分類器確認每筆 fixture 量測確實得到 §6.2 的中間結果，再交給 adapter。

    替身引擎以 ``cli.parent.parent``（即 ``side.bundle_dir``）為安裝目錄，所以這裡以 ``side.bundle_dir`` 為 bundle 根。
    """
    side = env.side(label)
    for record, wanted in pairs:
        assert daemon_identity.classify(record, side.manifest_doc, side.bundle_dir) == wanted, (record, wanted)
    return list(pairs)


class _ClassifySpy:
    """包住真的 ``daemon_identity.classify``：每次都呼叫真函式並原樣回傳，另記錄（量測內容, 實際回傳值）。

    不是替身：回傳值永遠是真分類器的結果；測試只用它觀察 adapter 交給分類器的量測與分類器實際的回傳。
    """

    def __init__(self, real: Any) -> None:
        self.real = real
        self.calls: list[tuple[Any, Any]] = []

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        result = self.real(*args, **kwargs)
        measurement = args[0] if args else kwargs.get("measurement")
        seen = copy.deepcopy(dict(measurement)) if isinstance(measurement, Mapping) else measurement
        self.calls.append((seen, result))
        return result


def _spy_classify(monkeypatch: pytest.MonkeyPatch) -> _ClassifySpy:
    """把 ``daemon_identity.classify`` 換成包住真函式的 spy。

    已以 ``from tools.stage3.daemon_identity import classify`` 綁定名稱的 ``tools.stage3.*`` 模組一併換上；
    之後才匯入的模組在匯入時就取得 spy。monkeypatch 在測試結束時還原。
    """
    real = daemon_identity.classify
    spy = _ClassifySpy(real)
    monkeypatch.setattr(daemon_identity, "classify", spy)
    for name, module in list(sys.modules.items()):
        if not name.startswith("tools.stage3.") or module is None or module is daemon_identity:
            continue
        bound = getattr(module, "classify", None)
        if bound is real or isinstance(bound, _ClassifySpy):
            monkeypatch.setattr(module, "classify", spy)
    return spy


def _assert_classified(spy: _ClassifySpy,
                       expected: Sequence[tuple[dict[str, Any], tuple[str | None, str | None]]]) -> None:
    """每筆 live 量測都交給了分類器，且真分類器對它的實際回傳值等於預期；不限定呼叫次數與順序。"""
    assert spy.calls, "daemon_identity.classify was not called"
    for measurement, result in spy.calls:
        wanted = [want for record, want in expected if record == measurement]
        assert wanted, ("classify received a measurement that is not a live record of this side", measurement)
        assert result == wanted[0], (measurement, result, wanted[0])
    for record, _ in expected:
        assert any(measurement == record for measurement, _ in spy.calls), ("live record not classified", record)


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["a_runtime", "b_launcher", "b_runtime", "b_start_end_differ", "none",
                                     "a_launcher", "a_none", "a_outside_install"])
def test_l23_daemon_impl_classified(tmp_path, monkeypatch, variant):
    """C-23（L23-5、L23-6；§6.2）：每筆 live 量測交給共用分類器 ``daemon_identity.classify``；兩側依本側 manifest
    宣告比對（A 須 python、B 須 rust），分類器回 None 或沒有量測一律不符。

    以 spy 包住真分類器，斷言它對每筆量測的實際回傳值（§6.2 兩張表的中間結果）；沒有量測時不得呼叫分類器。
    """
    env = _single(tmp_path, "l2")
    label = "A" if variant.startswith("a_") else "B"
    a_runtime, a_argv = _a_entry(env)
    a_launcher = _launcher(env.side("A")).resolve()
    b_launcher = _launcher(env.side("B")).resolve()
    if variant == "a_runtime":
        # 補 A 包 runtime 的 realpath 與符合 A entry 的 argv，分類器才會得 python（只給 SHA 會得 None）。
        pairs = [(_live(A_PID, a_runtime, argv=a_argv), PYTHON_OK), (_live(A_PID, a_runtime, argv=a_argv), PYTHON_OK)]
    elif variant == "a_launcher":
        # 行程是 A 包 launcher 本身（在安裝內、SHA 相符），A manifest 的 entry 仍指向 runtime；
        # argv 照 A entry 給，讓 image 成為唯一不成立的條件。
        pairs = [(_live(A_PID, a_launcher, argv=a_argv), IMAGE_NOT_ENTRY),
                 (_live(A_PID, a_launcher, argv=a_argv), IMAGE_NOT_ENTRY)]
    elif variant == "a_outside_install":
        # 其他欄位合法，只有 in_install=false；分類器依 reason 順序自己判（L23-5 不先篩量測）。
        pairs = [(_live(A_PID, a_runtime, argv=a_argv, in_install=False), NOT_IN_INSTALL),
                 (_live(A_PID, a_runtime, argv=a_argv, in_install=False), NOT_IN_INSTALL)]
    elif variant == "b_launcher":
        # 補 B 包 launcher 的 realpath；B 為退役形狀（ID-2a），走 rust 分支比對 launcher。
        pairs = [(_live(B_PID, b_launcher, argv=[b_launcher]), RUST_OK),
                 (_live(B_PID, b_launcher, argv=[b_launcher]), RUST_OK)]
    elif variant == "b_runtime":
        # B 側跑的是 Python runtime：B 包沒有 runtime（退役形狀），以 A 包 runtime 的 realpath 與其 SHA 代表；
        # in_install 照原 fixture 為真，只讓 image（不是 B 的 launcher）不成立。
        pairs = [(_live(B_PID, a_runtime, argv=a_argv), IMAGE_NOT_ENTRY),
                 (_live(B_PID, a_runtime, argv=a_argv), IMAGE_NOT_ENTRY)]
    elif variant == "b_start_end_differ":
        # 起點 launcher（rust）、終點 runtime（image_not_entry）；L23-5 起訖不一致照原規則填 None。
        pairs = [(_live(B_PID, b_launcher, argv=[b_launcher]), RUST_OK),
                 (_live(B_PID, a_runtime, argv=a_argv), IMAGE_NOT_ENTRY)]
    else:  # none、a_none：該側沒有任何 live 量測
        pairs = []
    expected = _expected_classification(env, label, pairs)
    env.engine.set(label, live=[record for record, _ in expected])
    spy = _spy_classify(monkeypatch)

    run = env.run(label)

    rows = _rows(run)
    assert len(rows) == 1, run.notes
    implementation = rows[0]["artifacts"]["daemon"]["implementation"]
    violations = _verify(env, label, run)
    if expected:
        _assert_classified(spy, expected)
    else:
        assert spy.calls == []
    if variant == "a_runtime":
        assert implementation == "python"
        assert violations == []
    elif variant == "b_launcher":
        assert implementation == "rust"
        assert violations == []
    elif variant == "none":
        assert implementation is None
        assert "deployed daemon unmeasured" in violations
    elif variant == "a_none":
        assert implementation is None
        assert "deployed daemon unmeasured" in violations
        assert "daemon implementation mismatch" in violations
    elif variant == "a_outside_install":
        assert implementation is None
        assert "deployed daemon outside install" in violations
        assert "daemon implementation mismatch" in violations
    elif variant == "a_launcher":
        assert implementation is None
        assert "daemon implementation mismatch" in violations
    else:
        assert implementation is None
        assert "daemon implementation mismatch" in violations
        assert "deployed daemon outside install" not in violations


@pytest.mark.core_portable
def test_l23_a_side_script_must_match_entry(tmp_path, monkeypatch):
    """C-34（§6.2，L23-5）：A 的 image 是 A 包 runtime、SHA 相符，但 argv 的腳本不在 A 包內 → 分類器回
    ``(None, argv_not_entry)``；A 預期 python → ``daemon implementation mismatch``（一般紅燈，不用 xfail）。
    """
    env = _single(tmp_path, "l2")
    a_runtime, a_argv = _a_entry(env)
    # 腳本與 A 包內的 entry 腳本位元組相同，但位置在 A 包外：只比 SHA 分不出來，必須比 argv 的 realpath。
    sources = [Path(item) for item in a_argv[1:] if item.endswith(".py")]
    assert len(sources) == 1, a_argv
    foreign = tmp_path / "elsewhere" / "py" / sources[0].name
    foreign.parent.mkdir(parents=True)
    shutil.copyfile(sources[0], foreign)
    argv = [a_argv[0]] + [str(foreign.resolve()) if item.endswith(".py") else item for item in a_argv[1:]]
    expected = _expected_classification(env, "A", [(_live(A_PID, a_runtime, argv=argv), ARGV_NOT_ENTRY),
                                                   (_live(A_PID, a_runtime, argv=argv), ARGV_NOT_ENTRY)])
    env.engine.set("A", live=[record for record, _ in expected])
    spy = _spy_classify(monkeypatch)

    run = env.run("A")

    rows = _rows(run)
    assert len(rows) == 1, run.notes
    assert rows[0]["artifacts"]["daemon"]["implementation"] is None
    violations = _verify(env, "A", run)
    _assert_classified(spy, expected)
    assert "daemon implementation mismatch" in violations


@pytest.mark.core_portable
def test_l23_daemon_live_outside_install(tmp_path):
    """C-24（L23-6）：任一 live 量測 ``in_install=false`` 或 ``error="image_unavailable"`` → ``deployed daemon outside install``。"""
    env = _single(tmp_path, "l2")
    launcher = _launcher(env.side("B"))
    scenarios = [
        [f23.live_record(4202, launcher), f23.live_record(4202, launcher, in_install=False)],
        [f23.live_record(4202, launcher), f23.live_record(5303, launcher, in_install=False, error="image_unavailable")],
    ]
    for round_, live in enumerate(scenarios, start=1):
        env.engine.behavior = f23.EngineBehavior(live=live)
        run = env.run("B", round=round_)
        assert len(_rows(run)) == 1, run.notes
        assert "deployed daemon outside install" in _verify(env, "B", run)


@pytest.mark.core_portable
def test_l23_context_mismatch_detects_wrong_report(tmp_path):
    """C-25（L2-3 第二道確認）：新 tp-* 是另一次執行留下的（stage3_context 不同）→ ``run context mismatch``。"""
    env = _single(tmp_path, "l2")
    other = dict(env.m.candidate_context_doc)
    other["run_id"] = "other-run-left-behind"
    env.engine.set(context={"sha256": "f" * 64, "context": other})

    run = env.run("B")

    assert len(_rows(run)) == 1, run.notes
    assert "run context mismatch" in _verify(env, "B", run)


@pytest.mark.core_portable
@pytest.mark.parametrize("path", ["precheck_fail", "engine_fail", "ok"])
def test_l23_endpoints_json_every_path(tmp_path, path):
    """C-26（L23-9）：每條路徑都寫 ``endpoints.json``；持久清單只列 ``m.endpoint``，裝置與鎖為空。"""
    for layer in ("l2", "l3"):
        env = _single(tmp_path, layer, name=f"env-{layer}")
        m = env.m
        if path == "precheck_fail":
            m = f23.with_suite(m, extra_args=("--verbose",))
        elif path == "engine_fail":
            if layer == "l2":
                env.engine.set(rc=1, tp_dirs=0)
            else:
                env.engine.set(rc=1, write_report=False)

        run = env.run("B", m=m)

        if path == "ok":
            assert run.status == "PASS", (layer, run.notes)
        else:
            assert run.status == "INFRA_ERROR", (layer, run.notes)
        document = _endpoints(run)
        assert document["endpoints"] == [m.endpoint], layer
        assert document["device_paths"] == [] and document["lock_paths"] == [], layer
        assert isinstance(document.get("ephemeral"), dict), layer


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_safety_not_checked_noted(tmp_path, layer):
    """C-27（L23-10、D7 (a)）：``meta.safety.checked=false`` → notes 記 ``<layer> safety not checked (s3:32)``，不因此 INFRA。"""
    env = _single(tmp_path, layer)

    run = env.run("B")

    assert f"{layer} safety not checked (s3:32)" in run.notes, run.notes
    assert run.identity.get("safety_checked") is False
    assert run.status == "PASS", run.notes


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["regression_in_l3", "windows_native_in_l2"])
def test_l23_runner_layer_mismatch(tmp_path, variant):
    """C-28（L23-1）：regression 只收 l2、realhw 只收 l3；windows-native 仍不支援（5B-4 前 Windows L2 必為 INFRA）。"""
    if variant == "regression_in_l3":
        env = _single(tmp_path, "l3")
        m = dataclasses.replace(env.m, case_ids=(REALHW_SINGLE, REG_PLAIN))
        run = env.run("B", m=m)
        assert run.status == "INFRA_ERROR"
        assert _has(run, "unsupported layer for regression runner"), run.notes
        assert _testpilot_calls(env) == []
        assert len(_realhw_calls(env)) == 1
        return

    env = _env(tmp_path, "l2", platform="windows")
    rows = fs.case_rows(env.repo)
    assert any(rows[case_id]["suite"] == "windows-native" for case_id in env.m.case_ids)
    run = env.run("B")
    assert run.status == "INFRA_ERROR"
    assert _has(run, "unsupported runner: windows-native"), run.notes
    assert len(_testpilot_calls(env)) == 1


@pytest.mark.core_portable
def test_l23_report_copy_integrity(tmp_path, monkeypatch):
    """C-29（L23-7）：複製後副本被改一個位元組 → INFRA ``report copy differs from the engine output``。"""
    env = _single(tmp_path, "l2")
    report_dir = Path(env.instance("B").report_dir).resolve()
    original = shutil.copytree
    tampered: list[Path] = []

    def tampering(src: Any, dst: Any, *args: Any, **kwargs: Any) -> Any:
        # 在 copytree 完成後竄改：Windows 的 copy2 直接用 CopyFile2，不經過 shutil.copyfile。
        result = original(src, dst, *args, **kwargs)
        target = Path(dst).resolve() / "report.json"
        if target.is_file() and target.is_relative_to(report_dir):
            with open(target, "ab") as stream:
                stream.write(b" ")
            tampered.append(target)
        return result

    monkeypatch.setattr(shutil, "copytree", tampering)

    run = env.run("B")

    assert len(_testpilot_calls(env)) == 1
    assert len(tampered) == 1, "竄改沒有發生，這支測試就沒有測到東西"
    assert run.status == "INFRA_ERROR"
    assert _has(run, "report copy differs from the engine output"), run.notes
    _assert_dispatched(run, env.m)


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"], ids=["l2-linux", "l3-linux"])
def test_all_runner_reports_match_frozen_required_set(tmp_path, layer):
    """C-30（U13，s3:1613）：T1 鎖的 Linux L2／L3 完整分母；兩側全 PASS、身分無違規、副本報告可直接交 T7 比較。"""
    env = _env(tmp_path, layer)
    lock = json.loads((env.repo / "tests" / "acceptance" / "stage3_required_cases.lock.json").read_text(encoding="utf-8"))
    required = set(required_cases.required_for_exit(lock, EXIT_IDS[layer], "linux"))
    assert set(env.m.case_ids) == required
    # §6.2 改用共用分類器後，A 的 live 量測要帶 D-PR0 的 argv 且符合 A entry 才會得 python；
    # 替身預設的量測列沒有 argv（分類器判 argv_missing），所以這裡補上合格量測（期望不變）。
    env.engine.set("A", live=_a_entry_live(env))

    reports: dict[str, Any] = {}
    for label in ("A", "B"):
        run = env.run(label)
        assert run.status == "PASS", (label, run.notes)
        assert _verify(env, label, run) == [], label
        rows = _rows(run)
        assert len(rows) == 1, label
        assert rows[0]["runner"] == RUNNER_NAME[layer]
        assert rows[0]["run_index"] == "0"
        reports[label] = f23.read_json(Path(run.report_dir) / REPORT_SUBDIR[layer] / "report.json")

    cases = fs.case_rows(env.repo)
    ref = f"{REPORT_SUBDIR[layer]}/report.json"

    def compare(a_report: Any, b_report: Any) -> dict[str, Any]:
        return compare_l2_reports(a_report, b_report, required_case_ids=set(required), cases=cases,
                                  registered_case_changes={}, now=f23.NOW, a_report_ref=ref, b_report_ref=ref)

    assert compare(reports["A"], reports["B"])["integrity"] == {"a": True, "b": True}
    dropped = copy.deepcopy(reports["B"])
    removed = dropped["results"].pop(0)["id"]
    assert compare(reports["A"], dropped)["missing"]["b"] == [removed]
    duplicated = copy.deepcopy(reports["B"])
    duplicated["results"].append(copy.deepcopy(duplicated["results"][0]))
    assert compare(reports["A"], duplicated)["integrity"]["b"] is False


def _step_clock(after_first: float) -> Any:
    """第一次讀取回 0.0（``run_side`` 以它為共用 deadline 起點），之後一律回 ``after_first``。

    之後的讀數固定，所以不論 adapter 在呼叫引擎前讀幾次時鐘，``deadline - now`` 都恰為 ``budget - after_first``。
    """
    ticks = iter([0.0])
    return lambda: next(ticks, after_first)


def _assert_remaining_timeout(call: dict[str, Any], expected: float) -> None:
    """C-31 判定：引擎呼叫的 timeout 是數值（bool 不算），且等於共用 deadline 在呼叫當下的剩餘時間。"""
    timeout = call["timeout"]
    assert isinstance(timeout, (int, float)) and not isinstance(timeout, bool), timeout
    assert timeout == pytest.approx(expected, abs=1e-6), (timeout, expected)


@pytest.mark.core_portable
def test_l23_timeout_shared_deadline(tmp_path):
    """C-31（L2-4、U11）：共用 deadline 已用光 → INFRA ``case not run after suite timeout``；未用光時引擎 timeout 取剩餘時間。

    三個時鐘情境：已用光（不呼叫引擎）、時鐘不動（timeout 不超過預算）、已耗部分預算（timeout 恰為剩餘期限，
    擋下「引擎重設完整預算」或「adapter 自己重新起算 deadline」的錯誤）。
    """
    # 判定本身的對照（不經 adapter）：重設完整預算、缺 timeout、bool 都必須被拒；正確剩餘時間放行。
    for bad in ({"timeout": 100.0}, {"timeout": None}, {"timeout": True}):
        with pytest.raises(AssertionError):
            _assert_remaining_timeout(bad, 60.0)
    _assert_remaining_timeout({"timeout": 60.0}, 60.0)

    for layer in ("l2", "l3"):
        env = _single(tmp_path, layer, name=f"env-{layer}")
        budget = float(env.m.suite.timeout_s)

        run = env.run("B", clock=_step_clock(budget + 1.0))

        assert env.runner.engine_calls() == [], layer
        assert run.status == "INFRA_ERROR", layer
        assert _has(run, "case not run after suite timeout"), (layer, run.notes)
        _assert_dispatched(run, env.m)

        before = len(env.runner.engine_calls())
        run = env.run("B", round=2, clock=lambda: 0.0)
        calls = env.runner.engine_calls()[before:]
        assert len(calls) == 1, (layer, run.notes)
        timeout = calls[0]["timeout"]
        assert isinstance(timeout, (int, float)) and not isinstance(timeout, bool), timeout
        assert 0 < timeout <= budget, timeout

        consumed = budget * 0.4
        before = len(env.runner.engine_calls())
        run = env.run("B", round=3, clock=_step_clock(consumed))
        calls = env.runner.engine_calls()[before:]
        assert len(calls) == 1, (layer, run.notes)
        _assert_remaining_timeout(calls[0], budget - consumed)


@pytest.mark.core_portable
def test_l23_daemon_pid_change_not_violation(tmp_path):
    """C-33（§12.2）：B 側起訖 live 量測 pid 不同，但 image SHA 相同且在安裝內 → 不算任何身分違規。"""
    env = _single(tmp_path, "l3")
    env.engine.set("B", end_pid=5303)

    run = env.run("B")

    rows = _rows(run)
    assert len(rows) == 1, run.notes
    live = rows[0]["deployed_content"]["daemon_live"]
    assert [item["pid"] for item in live] == [4202, 5303]
    assert rows[0]["artifacts"]["daemon"]["implementation"] == "rust"
    assert _verify(env, "B", run) == []


# ---------------------------------------------------------------- D-PR1b：依處置表選案（機制設計 r4 DP-6、DP-10）
#
# 處置表由 ``f23.freeze_disposition`` 合成並以單檔項目凍結進 ``m.tools``；本側集合一律用正式的
# ``tools.stage3.disposition`` 先做 fixture 自檢。L3 的「本側集合小於 tier」一律由處置表造成
# （manifest 維持完整分母），不靠縮小 ``m.case_ids``（那是沒有處置表時的 C-12）。

# tier 順序（p0-doctor 在 p0-blog-clean 之前）與字母序不同，可分辨依 ``run_ids`` 排序與依 tier 排序。
L3_SUBSET = ("p0-doctor", "p0-blog-clean", "p1-cmd-modes", "rm-topo-direct")
L3_SUBSET_3 = ("p0-doctor", "p0-blog-clean", "p1-cmd-modes")
TIER_MISMATCH_NOTE = "realhw tier selection differs from the frozen case set"
UNREQUESTED_NOTE = "report contains unrequested case"
SKIPPED_BY_TIMEOUT_NOTE = "case not run after suite timeout"


def _na_both(case_ids: Sequence[str]) -> dict[str, Any]:
    return {case_id: fd.na_both_fields() for case_id in case_ids}


def _l3_keep(env: f23.L23AbEnv, keep: Sequence[str], *, na_a: Sequence[str] = (), m: Any = None
             ) -> tuple[Any, str]:
    """本出口只留 ``keep``（兩側都跑）與 ``na_a``（只跑 B），其餘登記 NA_BOTH。"""
    manifest = env.m if m is None else m
    fields = _na_both([case_id for case_id in manifest.case_ids if case_id not in {*keep, *na_a}])
    fields.update({case_id: fd.na_a_fields() for case_id in na_a})
    return f23.freeze_disposition(manifest, fields)


def _side_set(m: Any, label: str) -> set[str]:
    """fixture 自檢：以正式 loader 與 ``execution_plan`` 算出本側在本段應交給引擎的案。"""
    side = next(item for item in m.sides if item.label == label)
    table = disposition.load_frozen(m)
    assert table is not None
    return set(disposition.plan_for_manifest(m, side, table).run_ids) & set(m.case_ids)


def _tier_order(m: Any, case_ids: Sequence[str]) -> list[str]:
    wanted = set(case_ids)
    return [case_id for case_id in f23.realhw_tier_ids(m.suite.tier) if case_id in wanted]


def _run_calls(env: f23.L23AbEnv, label: str, **kwargs: Any) -> tuple[Any, list[dict[str, Any]]]:
    """執行一側，回傳（結果, 這一次新增的引擎呼叫）。"""
    before = len(env.runner.engine_calls())
    run = env.run(label, **kwargs)
    return run, env.runner.engine_calls()[before:]


def _requested_ids(calls: Sequence[Mapping[str, Any]]) -> list[str]:
    """引擎實際被要求執行的案（依呼叫與參數順序）；realhw 以整個 tier 執行時記 ``<tier>``。"""
    ids: list[str] = []
    for call in calls:
        argv = [str(token) for token in call["argv"]]
        if call["kind"] == "testpilot":
            ids.extend(argv[index + 1] for index, token in enumerate(argv) if token == "--case")
        else:
            ids.append(argv[argv.index("--only") + 1] if "--only" in argv else "<tier>")
    return ids


def _assert_only_argv(argv: Sequence[Any]) -> None:
    tokens = [str(token) for token in argv]
    assert tokens.count("--only") == 1, tokens
    assert not any(token.partition("=")[0] in {"--tier", "--skip"} for token in tokens), tokens


def _na_files(run: Any) -> set[str]:
    root = Path(run.report_dir)
    return {path.relative_to(root).as_posix() for path in root.rglob("runner-observation.json")}


def _assert_na_records(run: Any, m: Any, expected: Mapping[str, str], sha256: str) -> None:
    """R3／DP-6：恰為 ``expected``（案 → 處置碼）各一筆 v2 NA 紀錄，且比較器的 v2 檢查接受。

    比較器的 ``load_case_runs`` 目前不掃 regression／realhw 目錄，所以直接以它的單一 run 載入與 v2 核對函式驗證。
    """
    runner = RUNNER_NAME[m.layer]
    root = Path(run.report_dir)
    assert _na_files(run) == {f"{case_id}/{runner}/1/runner-observation.json" for case_id in expected}, run.notes
    case_runners = disposition.runner_by_case(Path(m.repo_root) / m.case_list.path)
    for case_id, code in expected.items():
        run_dir = root / case_id / runner / "1"
        assert sorted(path.name for path in run_dir.iterdir()) == ["runner-observation.json"]
        document = json.loads((run_dir / "runner-observation.json").read_text(encoding="utf-8"))
        assert document == fd.na_record_v2(case_id, runner=runner, disposition=code, disposition_sha256=sha256)
        loaded = ab_diff._load_run(case_id, run_dir, root)
        assert ab_diff._na_record_valid(loaded, code, sha256, case_runners.get(case_id)), (case_id, loaded.problems)


@pytest.mark.core_portable
@pytest.mark.parametrize("scenario", ["l2_subset", "l3_subset", "empty_side"])
def test_l23_adapter_skips_engine_per_disposition(tmp_path, scenario):
    """T-15a（DP-10；R1、R4、R7）：處置規定本側不跑的案不交給引擎。

    - L2：``--case`` 只含本側集合，順序同 ``m.case_ids``；
    - L3：本側集合小於 tier 選案 → 依 tier 順序逐案 ``--only``，不用 ``--tier``／``--skip``；
    - 本側集合為空：不呼叫引擎、不做引擎前檢查與監管探測，照寫 NA 紀錄與 ``endpoints.json``；
      狀態比照 L1.5 adapter 的「只有 NA」（PASS、rc None、沒有身分列）。
    """
    if scenario == "empty_side":
        for layer in ("l2", "l3"):
            env = _env(tmp_path, layer, name=f"env-{layer}")
            # 模板內容與凍結 SHA 不符：若仍做引擎前檢查，本側會變成 INFRA。
            frozen = env.m.suite.testbed_template if layer == "l2" else env.m.suite.realhw_config_template
            path = env.repo / frozen.path
            path.write_bytes(path.read_bytes() + b"\n")
            m, sha = f23.freeze_disposition(env.m, _na_both(env.m.case_ids))
            for label in ("A", "B"):
                assert _side_set(m, label) == set()
                run = env.run(label, m=m)
                assert env.runner.calls == [], (layer, label, run.notes)
                assert run.status == "PASS", (layer, label, run.notes)
                assert run.rc is None
                assert _rows(run) == []
                assert run.identity.get("report_path") is None
                assert _endpoints(run)["endpoints"] == [m.endpoint]
                _assert_na_records(run, m, {case_id: fd.NA_BOTH for case_id in m.case_ids}, sha)
        return

    if scenario == "l2_subset":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_PLAIN_2, REG_PLAIN_3])
        m, sha = f23.freeze_disposition(env.m, {REG_PLAIN_2: fd.na_a_fields(), REG_PLAIN_3: fd.na_both_fields()})
        selected = {"A": {REG_PLAIN}, "B": {REG_PLAIN, REG_PLAIN_2}}
        skipped = {"A": {REG_PLAIN_2: fd.NA_A, REG_PLAIN_3: fd.NA_BOTH}, "B": {REG_PLAIN_3: fd.NA_BOTH}}
        for label in ("A", "B"):
            assert _side_set(m, label) == selected[label]
            run, calls = _run_calls(env, label, m=m)
            assert len(calls) == 1, run.notes
            expected = ["run", "serialwrap_regression"]
            for case_id in m.case_ids:
                if case_id in selected[label]:
                    expected.extend(["--case", case_id])
            assert [str(token) for token in calls[0]["argv"][1:]] == expected
            assert run.status == "PASS", (label, run.notes)
            _assert_na_records(run, m, skipped[label], sha)
        return

    env = _env(tmp_path, "l3")
    keep, na_a = ("p0-doctor", "p0-blog-clean"), ("p1-cmd-modes",)
    m, sha = _l3_keep(env, keep, na_a=na_a)
    na_both = {case_id: fd.NA_BOTH for case_id in m.case_ids if case_id not in {*keep, *na_a}}
    selected = {"A": set(keep), "B": {*keep, *na_a}}
    skipped = {"A": {**na_both, na_a[0]: fd.NA_A}, "B": na_both}
    for label in ("A", "B"):
        assert _side_set(m, label) == selected[label]
        run, calls = _run_calls(env, label, m=m)
        assert _requested_ids(calls) == _tier_order(m, selected[label]), (label, run.notes)
        for call in calls:
            _assert_only_argv(call["argv"])
        assert run.status == "PASS", (label, run.notes)
        _assert_na_records(run, m, skipped[label], sha)


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_full_disposition_keeps_5b3_behavior(tmp_path, layer):
    """B-01（R2、R6；守門列）：本出口全 FULL 的凍結處置表，引擎 argv、呼叫次數、報告路徑、身分列與沒有處置表時相同。"""
    env = _env(tmp_path, layer)
    m, _ = f23.freeze_disposition(env.m, {})
    table = disposition.load_frozen(m)
    assert {row.disposition for row in table.exit_rows(m.exit_item_id, m.platform).values()} == {fd.FULL}

    def shape(label: str, round_: int, manifest: Any) -> dict[str, Any]:
        before_supervisor = len(env.runner.supervisor_calls())
        run, calls = _run_calls(env, label, round=round_, m=manifest)
        inst = env.instance(label, round_)

        def normalized(token: Any) -> str:
            text = str(token)
            for path, marker in ((inst.report_dir, "<report>"), (inst.root, "<root>")):
                text = text.replace(str(Path(path).resolve()), marker).replace(str(path), marker)
            return text

        return {
            "argv": [[normalized(token) for token in call["argv"]] for call in calls],
            "status": run.status,
            "report_path": run.identity.get("report_path"),
            "rows": [row["case_ids"] for row in _rows(run)],
            "notes": list(run.notes),
            "na_files": _na_files(run),
            "supervisor_calls": len(env.runner.supervisor_calls()) - before_supervisor,
        }

    for label in ("A", "B"):
        without = shape(label, 1, env.m)
        with_table = shape(label, 2, m)
        assert len(without["argv"]) == 1 and without["status"] == "PASS", without
        if layer == "l3":
            assert "--tier" in without["argv"][0] and "--only" not in without["argv"][0]
        assert with_table == without, label


@pytest.mark.core_portable
@pytest.mark.parametrize(("layer", "side"), [("l2", "a"), ("l2", "b"), ("l3", "a"), ("l3", "b")],
                         ids=["l2-a", "l2-b", "l3-a", "l3-b"])
def test_l23_na_record_v2_written(tmp_path, layer, side):
    """B-02（R3、DP-6、EL-6）：NA_A 只在 A 側寫、B 側照跑；NA_BOTH 兩側都寫；紀錄通過比較器的 v2 檢查；
    只替本側本次分到的案寫；非預設地點一律不寫。"""
    label = side.upper()
    if layer == "l2":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_PLAIN_2, REG_PLAIN_3])
        controls, na_a, na_both = (REG_PLAIN,), REG_PLAIN_2, [REG_PLAIN_3]
        # 不在本次 manifest 的案也登記 NA_BOTH：不屬本次分到的案，不得替它寫紀錄。
        outside = {REG_DESTRUCTIVE: fd.na_both_fields()}
    else:
        env = _env(tmp_path, "l3")
        controls, na_a = ("p0-doctor", "p0-selftest"), "p0-cmd-async"
        na_both = [case_id for case_id in env.m.case_ids if case_id not in {*controls, na_a}]
        outside = {}
    fields = {**_na_both(na_both), na_a: fd.na_a_fields(), **outside}
    m, sha = f23.freeze_disposition(env.m, fields)
    skipped = {case_id: fd.NA_BOTH for case_id in na_both}
    if side == "a":
        skipped[na_a] = fd.NA_A
    selected = set(m.case_ids) - set(skipped)
    assert _side_set(m, label) == selected

    run, calls = _run_calls(env, label, m=m)

    assert sorted(_requested_ids(calls)) == sorted(selected), run.notes
    assert run.status == "PASS", run.notes
    _assert_na_records(run, m, skipped, sha)

    # 非預設地點（EL-6）：控制案登記在 EL-2、manifest 也在 EL-2；本段只跑控制案，不寫任何 NA 紀錄。
    fields.update({case_id: {"execution_location": "EL-2"} for case_id in controls})
    elsewhere, _ = f23.freeze_disposition(env.m, fields)
    elsewhere = dataclasses.replace(elsewhere, execution_location="EL-2")
    assert _side_set(elsewhere, label) == set(controls)

    run, calls = _run_calls(env, label, round=2, m=elsewhere)

    assert sorted(_requested_ids(calls)) == sorted(controls), run.notes
    assert _na_files(run) == set()
    assert run.status == "PASS", run.notes


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_na_record_write_failure_is_infra(tmp_path, layer):
    """B-03（R3）：NA 紀錄寫不進去 → 本側 INFRA，不得當成已寫。"""
    if layer == "l2":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_PLAIN_3])
        blocked = REG_PLAIN_3
        m, _ = f23.freeze_disposition(env.m, _na_both([blocked]))
    else:
        env = _env(tmp_path, "l3")
        blocked = "p0-cmd-async"
        m, _ = _l3_keep(env, ("p0-doctor", "p0-selftest"))
    # 案目錄的位置放一個一般檔案，NA 紀錄的目錄就建不起來（各平台一致）。
    (Path(env.instance("B").report_dir) / blocked).write_text("占位\n", encoding="utf-8")

    run, calls = _run_calls(env, "B", m=m)

    requested = _requested_ids(calls)
    assert blocked not in requested and "<tier>" not in requested, (requested, run.notes)
    assert run.status == "INFRA_ERROR", run.notes
    assert any(blocked in note for note in run.notes), run.notes
    assert not _has(run, TIER_MISMATCH_NOTE), run.notes


@pytest.mark.core_portable
def test_l23_preflight_ignores_na_cases(tmp_path):
    """B-04（R1、R5）：處置規定本側不跑的破壞性案或需要額外能力（remote 容器）的案，不影響本側的執行前檢查與選案。"""
    env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_DESTRUCTIVE])
    assert f23.destructive_cases(env.repo, env.m.case_ids) == [REG_DESTRUCTIVE]
    doc = _template_doc("l2")
    doc["allow_destructive"] = False
    forbidding = f23.with_template(env.m, doc)
    m, _ = f23.freeze_disposition(forbidding, _na_both([REG_DESTRUCTIVE]))

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == [REG_PLAIN], run.notes
    assert run.status == "PASS", run.notes

    # NA_A：A 側不受影響；B 側仍要跑那個破壞性案，檢查照擋（只看本側集合，不是一律放行）。
    m, _ = f23.freeze_disposition(forbidding, {REG_DESTRUCTIVE: fd.na_a_fields()})
    run, calls = _run_calls(env, "A", round=2, m=m)
    assert _requested_ids(calls) == [REG_PLAIN], run.notes
    assert run.status == "PASS", run.notes
    run, calls = _run_calls(env, "B", round=2, m=m)
    assert calls == [], run.notes
    assert run.status == "INFRA_ERROR"
    assert _has(run, "destructive cases selected but testbed forbids them"), run.notes

    env = _env(tmp_path, "l3", name="env-l3")
    remote = [case_id for case_id in env.m.case_ids if case_id.startswith("rm-")]
    m, _ = f23.freeze_disposition(f23.with_suite(env.m, tier="p0,p1"), _na_both(remote))
    assert remote and _side_set(m, "B") == set(f23.realhw_tier_ids("p0,p1"))

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == ["<tier>"], run.notes
    argv = calls[0]["argv"]
    assert argv[argv.index("--tier") + 1] == "p0,p1"
    assert run.status == "PASS", run.notes


def _records_with_argv(node: Any, argv: list[str]) -> list[Mapping[str, Any]]:
    """``realhw-run.json`` 中 ``argv`` 等於指定值的紀錄（不指定外層容器的鍵名）。"""
    found: list[Mapping[str, Any]] = []
    if isinstance(node, Mapping):
        if node.get("argv") == argv:
            found.append(node)
        for value in node.values():
            found.extend(_records_with_argv(value, argv))
    elif isinstance(node, list):
        for value in node:
            found.extend(_records_with_argv(value, argv))
    return found


@pytest.mark.core_portable
def test_l3_subset_runs_only_in_tier_order(tmp_path):
    """B-05（R7）：逐案 argv 都是 ``--only <id>``、沒有 ``--tier``／``--skip``，順序等於 tier 凍結選案；
    監管檢查與寫 config 各只做一次且在第一案之前；每次呼叫的 argv、rc、起訖時間都記在 ``realhw-run.json``。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET)
    assert _side_set(m, "B") == set(L3_SUBSET)
    expected = _tier_order(m, L3_SUBSET)
    assert len(expected) == 4
    assert expected != sorted(L3_SUBSET)
    assert expected != [case_id for case_id in m.case_ids if case_id in L3_SUBSET]
    failing = expected[2]
    env.engine.set_case(failing, verdicts={failing: "FAIL"})

    def mark_config(record: dict[str, Any]) -> None:
        # 呼叫結束後在 config 檔尾加一個空白；之後若重寫 config，這些空白會消失。
        path = Path(record["config"])
        path.write_bytes(path.read_bytes() + b" ")

    env.engine.after_call = mark_config
    inst = env.instance("B")

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run.notes
    for call in calls:
        argv = [str(token) for token in call["argv"]]
        _assert_only_argv(argv)
        assert argv[0] == sys.executable and argv[1:3] == ["-m", "realhw"]
        assert Path(argv[argv.index("--config") + 1]) == Path(inst.root) / "realhw-config.json"
        assert call["cwd"] is not None and Path(call["cwd"]).resolve() == Path(m.repo_root).resolve()
    report_dirs = {call["argv"][call["argv"].index("--report-dir") + 1] for call in calls}
    assert len(report_dirs) == len(calls), report_dirs

    supervisor = env.runner.supervisor_calls()
    assert len([call for call in supervisor if "supervision-mode" in call["argv"]]) == 1
    assert len(env.runner.of_kind("systemctl")) == 4  # user／system × is-enabled／is-active，一輪
    first_case = env.runner.calls.index(calls[0])
    assert all(env.runner.calls.index(call) < first_case for call in supervisor)

    seen = [record["config_bytes"] for record in env.engine.invocations]
    assert seen == [seen[0] + b" " * index for index in range(len(expected))]
    config = json.loads(seen[0])
    assert config["serialwrap_exe"] == str(env.side("B").cli_exe)
    assert config["endpoint"] == m.endpoint

    assert run.status == "FAIL", run.notes
    assert run.identity.get("supervisor_absent") is True
    document = f23.read_json(Path(run.report_dir) / "realhw-run.json")
    for case_id, call in zip(expected, calls):
        records = _records_with_argv(document, [str(token) for token in call["argv"]])
        assert records, (case_id, document)
        for record in records:
            assert record.get("rc") == (1 if case_id == failing else 0), (case_id, record)
            assert record.get("started_at_utc") and record.get("finished_at_utc"), (case_id, record)
    assert [record["case_id"] for record in document["runs"]] == expected
    assert [record["argv"] for record in document["runs"]] == [[str(token) for token in call["argv"]] for call in calls]
    assert "argv" not in document
    assert document["rc"] == 1 and run.rc == 1  # 彙總 rc 取最大值


@pytest.mark.core_portable
def test_l3_subset_case_outside_tier_is_infra(tmp_path):
    """B-06（R7）：本側集合小於 tier 選案時，只要有一案不在 tier 的凍結選案內 → INFRA，引擎與監管探測都不呼叫。"""
    env = _env(tmp_path, "l3")
    narrowed = f23.with_suite(env.m, tier="p0")
    inside, mixed = ("p0-doctor", "p0-selftest"), ("p0-doctor", "p1-cmd-modes")
    assert set(inside) < set(f23.realhw_tier_ids("p0")) and "p1-cmd-modes" not in f23.realhw_tier_ids("p0")

    # 正向對照：本側集合全在 tier 內 → 逐案執行。沒有這一步，下面的「0 次呼叫」在舊行為下也成立。
    m, _ = _l3_keep(env, inside, m=narrowed)
    run, calls = _run_calls(env, "B", m=m)
    assert _requested_ids(calls) == _tier_order(m, inside), run.notes
    assert run.status == "PASS", run.notes

    m, _ = _l3_keep(env, mixed, m=narrowed)
    assert _side_set(m, "B") == set(mixed)
    supervisor_before = len(env.runner.supervisor_calls())

    run, calls = _run_calls(env, "B", round=2, m=m)

    assert calls == [], run.notes
    assert len(env.runner.supervisor_calls()) == supervisor_before
    assert run.status == "INFRA_ERROR"
    assert _has(run, TIER_MISMATCH_NOTE), run.notes


@pytest.mark.core_portable
@pytest.mark.parametrize("failure", ["launch_error", "timeout", "preflight_refused", "report_invalid"])
def test_l3_subset_one_case_infra_continues(tmp_path, failure):
    """B-07（R7）：某一案啟動失敗、逾時、preflight 拒跑或報告不可核對 → 本側 INFRA，其餘案照常執行；
    另有可核對的 FAIL（在出問題那案之前或之後）時本側為 FAIL。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET)
    expected = _tier_order(m, L3_SUBSET)
    bad = expected[1]
    behavior = {
        "launch_error": {"launch_error": OSError("synthetic launch failure")},
        "timeout": {"timed_out": True},  # 時鐘不動：共用期限未用完
        "preflight_refused": {"rc": 2, "results_override": []},
        "report_invalid": {"raw_report": "{不是 JSON\n"},
    }[failure]

    for round_, failing in enumerate((None, expected[0], expected[3]), start=1):
        env.engine.by_case.clear()
        env.engine.set_case(bad, **behavior)
        if failing is not None:
            env.engine.set_case(failing, verdicts={failing: "FAIL"})

        run, calls = _run_calls(env, "B", round=round_, m=m)

        assert _requested_ids(calls) == expected, (failing, run.notes)
        assert run.status == ("INFRA_ERROR" if failing is None else "FAIL"), (failing, run.notes)
        assert any(bad in note for note in run.notes), (failing, run.notes)
        rows = [row["case_ids"] for row in _rows(run)]
        for case_id in expected:
            if case_id != bad:
                assert rows.count([case_id]) == 1, (failing, case_id, rows)
        document = f23.read_json(Path(run.report_dir) / "realhw-run.json")
        assert [record["case_id"] for record in document["runs"]] == expected, (failing, document)
        others = 1 if failing is not None else 0
        aggregated = {"launch_error": None, "timeout": others, "preflight_refused": 2, "report_invalid": others}
        assert document["rc"] == aggregated[failure] and run.rc == aggregated[failure], (failing, document)


@pytest.mark.core_portable
def test_l3_subset_shared_deadline(tmp_path):
    """B-08（R7）：整段共用一個 suite 期限；第 2 案後用完，剩下的案不執行並各留一筆說明，本側 INFRA。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET)
    expected = _tier_order(m, L3_SUBSET)
    budget = float(m.suite.timeout_s)
    now = [0.0]

    def advance(_record: dict[str, Any]) -> None:
        # 由引擎呼叫事件推進時鐘：第 1 案用掉 40%，第 2 案結束時恰到期限（run_side 外層的逾時檢查不觸發）。
        now[0] = budget * 0.4 if len(env.engine.invocations) == 1 else budget

    env.engine.after_call = advance

    run, calls = _run_calls(env, "B", m=m, clock=lambda: now[0])

    assert _requested_ids(calls) == expected[:2], run.notes
    _assert_remaining_timeout(calls[0], budget)
    _assert_remaining_timeout(calls[1], budget - budget * 0.4)
    assert run.status == "INFRA_ERROR", run.notes
    skipped = [note for note in run.notes if SKIPPED_BY_TIMEOUT_NOTE in note]
    assert sorted(skipped) == sorted(f"{case_id}: {SKIPPED_BY_TIMEOUT_NOTE}" for case_id in expected[2:]), run.notes


def _associates(node: Any, case_id: str, digest: str) -> bool:
    """合成檔是否（在 ``results`` 之外的任一處）把 ``case_id`` 與 ``digest`` 對在一起；不指定鍵名。"""
    if isinstance(node, Mapping):
        value = node.get(case_id)
        if value == digest or (isinstance(value, Mapping) and digest in value.values()):
            return True
        texts = [item for item in node.values() if isinstance(item, str)]
        if digest in texts and any(text == case_id or f"cases/{case_id}/" in text for text in texts):
            return True
        return any(_associates(item, case_id, digest) for key, item in node.items() if key != "results")
    if isinstance(node, list):
        return any(_associates(item, case_id, digest) for item in node)
    return False


def _assert_preserved_and_merged(run: Any, records: Sequence[Mapping[str, Any]], case_ids: Sequence[str]
                                 ) -> dict[str, Any]:
    """逐案原始報告保存在 ``realhw/cases/<id>/``（位元組同引擎輸出）；``realhw/report.json`` 由它們合成。"""
    root = Path(run.report_dir) / "realhw"
    originals: dict[str, Any] = {}
    digests: dict[str, str] = {}
    for record in records:
        case_id = record["only"]
        files = record["files"]
        assert {"report.json", "report.md", f"{case_id}/evidence.log"} <= set(files), (case_id, sorted(files))
        for relative, data in files.items():
            assert (root / "cases" / case_id / relative).read_bytes() == data, (case_id, relative)
        originals[case_id] = json.loads(files["report.json"].decode("utf-8"))
        digests[case_id] = hashlib.sha256(files["report.json"]).hexdigest()
    assert sorted(originals) == sorted(case_ids)

    merged = f23.read_json(root / "report.json")
    assert set(merged) == {"merged", "results"}  # 頂層不帶任何一案的 meta
    assert merged["merged"] == {
        "schema": "stage3-l3-merged.v1",
        "cases": [{"case_id": case_id, "report": f"cases/{case_id}/report.json",
                   "report_sha256": digests[case_id]} for case_id in case_ids],
    }
    assert merged["results"] == [row for case_id in case_ids for row in originals[case_id]["results"]]
    for case_id in case_ids:
        for other in case_ids:
            assert _associates(merged, other, digests[case_id]) is (other == case_id), (other, case_id, merged)
    assert run.identity.get("report_path") == "realhw/report.json"
    return merged


@pytest.mark.core_portable
def test_l3_subset_reports_preserved_and_merged(tmp_path):
    """B-09（R7）：逐案原始報告位元組相同；合成檔依執行順序串接並帶各原始報告的 SHA256；
    某案缺報告時合成檔不含該案，T7 的 ``compare_l2_reports`` 判缺案。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)

    run_a, calls = _run_calls(env, "A", m=m)

    assert _requested_ids(calls) == expected, run_a.notes
    merged_a = _assert_preserved_and_merged(run_a, env.engine.invocations, expected)
    assert run_a.status == "PASS", run_a.notes

    missing = expected[1]
    env.engine.set_case(missing, write_report=False)
    before = len(env.engine.invocations)

    run_b, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run_b.notes
    assert run_b.status == "INFRA_ERROR", run_b.notes
    present = [case_id for case_id in expected if case_id != missing]
    records = [record for record in env.engine.invocations[before:] if record["only"] != missing]
    merged_b = _assert_preserved_and_merged(run_b, records, present)
    assert not (Path(run_b.report_dir) / "realhw" / "cases" / missing / "report.json").exists()

    ref = "realhw/report.json"
    compared = compare_l2_reports(merged_a, merged_b, required_case_ids=set(expected),
                                  cases=fs.case_rows(env.repo), registered_case_changes={}, now=f23.NOW,
                                  a_report_ref=ref, b_report_ref=ref)
    assert compared["missing"] == {"a": [], "b": [missing]}
    assert compared["integrity"] == {"a": True, "b": False}
    assert compared["verdict"] != "PASS"

    # 另一案的報告多帶缺報告案的 PASS 列：不得拿來補滿；處置表規定不跑的案的列照留（R8 的證據）。
    env.engine.by_case.clear()
    env.engine.set_case(missing, write_report=False)
    env.engine.set_case(expected[0], extra_ids=(missing, "p0-cmd-async"))

    run_c, calls = _run_calls(env, "B", round=2, m=m)

    merged_c = f23.read_json(Path(run_c.report_dir) / "realhw" / "report.json")
    assert [row["id"] for row in merged_c["results"]] == [expected[0], "p0-cmd-async", expected[2]]
    assert [item["case_id"] for item in merged_c["merged"]["cases"]] == present
    assert run_c.status == "INFRA_ERROR", run_c.notes
    assert any(UNREQUESTED_NOTE in note and missing in note for note in run_c.notes), run_c.notes

    # 逾時的案即使留下報告檔也不併入（該次執行沒有跑完）。
    env.engine.by_case.clear()
    env.engine.set_case(missing, timed_out=True)

    def late_report(record: dict[str, Any]) -> None:
        if record["only"] == missing:
            directory = Path(record["report_dir"])
            directory.mkdir(parents=True, exist_ok=True)
            (directory / "report.json").write_text(
                json.dumps({"meta": {}, "results": [{"id": missing, "verdict": "PASS"}]}), encoding="utf-8")

    env.engine.after_call = late_report

    run_d, calls = _run_calls(env, "A", round=2, m=m)

    merged_d = f23.read_json(Path(run_d.report_dir) / "realhw" / "report.json")
    assert [row["id"] for row in merged_d["results"]] == present
    assert [item["case_id"] for item in merged_d["merged"]["cases"]] == present
    assert run_d.status == "INFRA_ERROR", run_d.notes


@pytest.mark.core_portable
def test_l3_subset_merged_keeps_duplicate_of_reported_case(tmp_path):
    """R7：某案的報告多帶另一個「自己也有報告」的案的列 → 合成檔保留重複與其 FAIL，
    T7 的 ``compare_l2_reports`` 看得見（不得濾成乾淨完整的合成檔）。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)
    carrier, duplicated = expected[0], expected[1]

    run_a, _ = _run_calls(env, "A", m=m)
    env.engine.set_case(carrier, extra_ids=(duplicated,), verdicts={duplicated: "FAIL"})

    run_b, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run_b.notes
    assert run_b.status == "INFRA_ERROR", run_b.notes
    merged_a = f23.read_json(Path(run_a.report_dir) / "realhw" / "report.json")
    merged_b = f23.read_json(Path(run_b.report_dir) / "realhw" / "report.json")
    assert [(row["id"], row["verdict"]) for row in merged_b["results"]] == [
        (carrier, "PASS"), (duplicated, "FAIL"), (duplicated, "PASS"), (expected[2], "PASS")]
    ref = "realhw/report.json"
    compared = compare_l2_reports(merged_a, merged_b, required_case_ids=set(expected),
                                  cases=fs.case_rows(env.repo), registered_case_changes={}, now=f23.NOW,
                                  a_report_ref=ref, b_report_ref=ref)
    assert compared["duplicates"] == {"a": [], "b": [duplicated]}
    assert compared["integrity"] == {"a": True, "b": False}
    assert compared["b_failures"] == [duplicated]
    assert compared["verdict"] == "FAIL"


@pytest.mark.core_portable
def test_l3_subset_merged_refused_case_stays_missing(tmp_path):
    """R7：某案 preflight 拒跑（rc 2、``results`` 空）而另一案的報告多帶它的 PASS 列 → 合成檔不得因此補滿。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)
    carrier, refused = expected[0], expected[1]

    run_a, _ = _run_calls(env, "A", m=m)
    env.engine.set_case(carrier, extra_ids=(refused,))
    env.engine.set_case(refused, rc=2, results_override=[])

    run_b, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run_b.notes
    assert run_b.status == "INFRA_ERROR", run_b.notes
    merged_a = f23.read_json(Path(run_a.report_dir) / "realhw" / "report.json")
    merged_b = f23.read_json(Path(run_b.report_dir) / "realhw" / "report.json")
    assert [row["id"] for row in merged_b["results"]] == [carrier, expected[2]]
    ref = "realhw/report.json"
    compared = compare_l2_reports(merged_a, merged_b, required_case_ids=set(expected),
                                  cases=fs.case_rows(env.repo), registered_case_changes={}, now=f23.NOW,
                                  a_report_ref=ref, b_report_ref=ref)
    assert compared["missing"] == {"a": [], "b": [refused]}
    assert compared["integrity"] == {"a": True, "b": False}
    assert compared["verdict"] != "PASS"


@pytest.mark.core_portable
def test_l3_subset_identity_row_per_run(tmp_path):
    """B-10（R7）：每次引擎呼叫一筆身分列（``case_ids`` 只含該案）；任一筆身分不符即違規。"""
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run.notes
    rows = _rows(run)
    assert sorted(row["case_ids"] for row in rows) == sorted([case_id] for case_id in expected), run.notes
    assert {row["runner"] for row in rows} == {"realhw"}
    assert _verify(env, "B", run, m) == []

    other = dict(m.candidate_context_doc)
    other["run_id"] = "other-run-left-behind"
    mismatches = (
        ({"meta_patch": lambda meta: meta["cli_identity"].__setitem__("pinned", False)}, "cli not pinned"),
        ({"context": {"sha256": "f" * 64, "context": other}}, "run context mismatch"),
        ({"meta_patch": _drop_daemon_sha}, "daemon sha256 mismatch"),
    )
    for round_, (behavior, violation) in enumerate(mismatches, start=2):
        env.engine.by_case.clear()
        env.engine.set_case(expected[-1], **behavior)  # 只有非第一案的身分不符
        run, calls = _run_calls(env, "B", round=round_, m=m)
        assert len(_rows(run)) == len(expected), (violation, run.notes)
        assert violation in _verify(env, "B", run, m), violation

    env.engine.by_case.clear()
    env.engine.set_case(expected[-1], write_report=False)
    run, calls = _run_calls(env, "B", round=len(mismatches) + 2, m=m)
    assert sorted(row["case_ids"] for row in _rows(run)) == sorted([case_id] for case_id in expected), run.notes
    assert "cli not pinned" in _verify(env, "B", run, m)


@pytest.mark.core_portable
def test_l3_subset_merged_write_failure_is_infra(tmp_path, monkeypatch):
    """R7：合成檔寫不出來 → 本側 INFRA（已有 FAIL 時仍 FAIL），``report_path`` 不得指向不存在的檔。"""
    from tools.stage3.suites import l23_common

    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)
    original = l23_common.write_json

    def write_json(path: Path, value: Any) -> None:
        if Path(path).name == "report.json" and Path(path).parent.name == "realhw":
            raise OSError(28, "No space left on device")
        original(path, value)

    monkeypatch.setattr(l23_common, "write_json", write_json)

    for round_, failing in enumerate((None, expected[0]), start=1):
        env.engine.by_case.clear()
        if failing is not None:
            env.engine.set_case(failing, verdicts={failing: "FAIL"})

        run, calls = _run_calls(env, "B", round=round_, m=m)

        assert _requested_ids(calls) == expected, run.notes
        assert run.status == ("INFRA_ERROR" if failing is None else "FAIL"), (failing, run.notes)
        assert _has(run, "realhw merged report write failed"), run.notes
        assert run.identity.get("report_path") is None
        assert (Path(run.report_dir) / "realhw-run.json").is_file()


@pytest.mark.core_portable
def test_l3_subset_unexpected_error_keeps_fail(tmp_path, monkeypatch):
    """R7：某一案的判讀拋出非預期例外 → 該案記 note、其餘案照常執行，先前取得的 FAIL 不遺失。"""
    from tools.stage3.suites import l23_common

    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)
    failing, broken = expected[0], expected[1]
    env.engine.set_case(failing, verdicts={failing: "FAIL"})
    original = l23_common.judge_report

    def judge_report(*args: Any, **kwargs: Any) -> Any:
        if tuple(kwargs["engine_cases"]) == (broken,):
            raise RuntimeError("synthetic judge failure")
        return original(*args, **kwargs)

    monkeypatch.setattr(l23_common, "judge_report", judge_report)

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run.notes
    assert run.status == "FAIL", run.notes
    assert any(broken in note and "RuntimeError" in note for note in run.notes), run.notes
    assert not any("synthetic judge failure" in note for note in run.notes), run.notes
    assert sorted(row["case_ids"] for row in _rows(run)) == sorted([case_id] for case_id in expected), run.notes
    assert "cli not pinned" in _verify(env, "B", run, m)
    merged = f23.read_json(Path(run.report_dir) / "realhw" / "report.json")
    assert [row["id"] for row in merged["results"]] == [expected[0], expected[2]]


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_unrequested_na_case_in_report_is_infra(tmp_path, layer):
    """B-11（R8）：引擎報告出現處置規定本側不跑的案 → INFRA ``report contains unrequested case``。"""
    if layer == "l2":
        env = _env(tmp_path, "l2", case_ids=[REG_PLAIN, REG_PLAIN_2])
        unrequested = REG_PLAIN_2
        m, _ = f23.freeze_disposition(env.m, _na_both([unrequested]))
        expected = [REG_PLAIN]
    else:
        env = _env(tmp_path, "l3")
        unrequested = "p0-cmd-async"
        keep = ("p0-doctor", "p0-selftest")
        m, _ = _l3_keep(env, keep)
        expected = _tier_order(m, keep)
    env.engine.set(extra_ids=(unrequested,))

    run, calls = _run_calls(env, "B", m=m)

    assert _requested_ids(calls) == expected, run.notes
    assert run.status == "INFRA_ERROR", run.notes
    assert any(UNREQUESTED_NOTE in note and unrequested in note for note in run.notes), run.notes


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_unreadable_disposition_is_infra(tmp_path, layer):
    """B-12（R1；編排者裁定 2026-12-22 第 3 項）：處置表已凍結但讀不到、格式不合或 SHA 不符 → 本側 INFRA，
    引擎、監管探測等外部命令都是 0 次，也不寫 NA 紀錄與引擎設定檔；不得退回「沒有處置表」的行為。"""
    env = _env(tmp_path, layer)
    contract = env.repo / fd.CONTRACT_REL
    config_name = {"l2": "testbed.yaml", "l3": "realhw-config.json"}[layer]

    def unreadable(m: Any) -> Any:
        contract.unlink()
        return m

    def malformed(m: Any) -> Any:
        data = b"approved_revision: 1\nrows: not-a-list\n"
        contract.write_bytes(data)
        kept = tuple(item for item in m.tools if item.path != fd.CONTRACT_REL)
        frozen = ab_manifest.FrozenFile(path=fd.CONTRACT_REL, sha256=hashlib.sha256(data).hexdigest())
        return dataclasses.replace(m, tools=(*kept, frozen))  # SHA 相符、內容不合法

    def sha_mismatch(m: Any) -> Any:
        contract.write_bytes(contract.read_bytes() + b"\n")  # 凍結後內容改動
        return m

    for round_, defect in enumerate((unreadable, malformed, sha_mismatch), start=1):
        name = defect.__name__
        m, _ = f23.freeze_disposition(env.m, {})  # 每輪先寫一份完好的處置檔再弄壞
        m = defect(m)
        with pytest.raises(disposition.DispositionError):  # fixture 自檢
            disposition.load_frozen(m)
        before = len(env.runner.calls)

        run = env.run("B", round=round_, m=m)

        assert env.runner.calls[before:] == [], (name, run.notes)
        assert run.status == "INFRA_ERROR", (name, run.notes)
        assert _has(run, "case disposition unavailable"), (name, run.notes)
        assert _rows(run) == [], name
        assert _na_files(run) == set(), name
        assert not (Path(env.instance("B", round_).root) / config_name).exists(), name
        assert _endpoints(run)["endpoints"] == [m.endpoint], name


# ---------------------------------------------------------------- 逾時後的報告（R9）


def _timeout_note(case_id: str) -> str:
    return f"{case_id}: {SKIPPED_BY_TIMEOUT_NOTE}"


def _result_row(case_id: str, verdict: str) -> dict[str, Any]:
    return {"id": case_id, "verdict": verdict}


@pytest.mark.core_portable
@pytest.mark.parametrize("report", ["fail_report", "pass_report", "invalid_report", "no_report"])
def test_l3_subset_timeout_keeps_verified_fail(tmp_path, report):
    """R9（R7）：逾時判定與報告核對分開。逾時那一案的現存報告照平常方式核對——

    可核對且為 FAIL → 併入該案的 FAIL 列、本側 FAIL；可核對而非 FAIL → 不併入、INFRA；不可核對 → 不併入、
    INFRA；沒有報告 → 不併入、缺值身分列、INFRA。逐案原始報告一律照原樣保存，逾時說明一律保留。
    """
    env = _env(tmp_path, "l3")
    m, _ = _l3_keep(env, L3_SUBSET_3)
    expected = _tier_order(m, L3_SUBSET_3)
    before, bad, after = expected
    rounds = iter(range(1, 20))

    def execute(label: str = "B", **behavior: Any) -> tuple[Any, dict[str, Any], dict[str, Any], dict[str, Any]]:
        """``bad`` 那一案依 ``behavior`` 執行；回傳（結果, 合成檔, ``bad`` 的呼叫紀錄, ``bad`` 的 runs 紀錄）。"""
        env.engine.by_case.clear()
        env.engine.set_case(bad, **behavior)
        start = len(env.engine.invocations)
        run, calls = _run_calls(env, label, round=next(rounds), m=m)
        assert _requested_ids(calls) == expected, (behavior, run.notes)  # 時鐘不動：其餘案照常執行
        assert _timeout_note(bad) in run.notes, (behavior, run.notes)
        assert sorted(row["case_ids"] for row in _rows(run)) == sorted([case_id] for case_id in expected), run.notes
        record = next(item for item in env.engine.invocations[start:] if item["only"] == bad)
        for relative, data in record["files"].items():
            assert (Path(run.report_dir) / "realhw" / "cases" / bad / relative).read_bytes() == data, relative
        document = f23.read_json(Path(run.report_dir) / "realhw-run.json")
        entry = next(item for item in document["runs"] if item["case_id"] == bad)
        assert entry["timed_out"] is True, document
        merged = f23.read_json(Path(run.report_dir) / "realhw" / "report.json")
        return run, merged, record, entry

    def assert_not_merged(run: Any, merged: Mapping[str, Any], context: Any) -> None:
        assert run.status == "INFRA_ERROR", (context, run.notes)
        assert [row["id"] for row in merged["results"]] == [before, after], (context, merged)
        assert [item["case_id"] for item in merged["merged"]["cases"]] == [before, after], (context, merged)

    if report == "fail_report":
        run_a, _ = _run_calls(env, "A", round=next(rounds), m=m)
        run, merged, record, _ = execute(verdicts={bad: "FAIL"}, timeout_after_report=True)
        assert run.status == "FAIL", run.notes
        assert [(row["id"], row["verdict"]) for row in merged["results"]] == [
            (before, "PASS"), (bad, "FAIL"), (after, "PASS")]
        assert [item["case_id"] for item in merged["merged"]["cases"]] == expected
        assert merged["merged"]["cases"][1] == {
            "case_id": bad, "report": f"cases/{bad}/report.json",
            "report_sha256": hashlib.sha256(record["files"]["report.json"]).hexdigest()}
        assert run.identity.get("report_path") == "realhw/report.json"
        assert _verify(env, "B", run, m) == []  # 身分列是逾時那次報告的實際量測值
        ref = "realhw/report.json"
        compared = compare_l2_reports(
            f23.read_json(Path(run_a.report_dir) / "realhw" / "report.json"), merged, required_case_ids=set(expected),
            cases=fs.case_rows(env.repo), registered_case_changes={}, now=f23.NOW, a_report_ref=ref, b_report_ref=ref)
        assert compared["b_failures"] == [bad]

        # 同一份逾時報告裡該案的非 FAIL 列不得併入。
        run, merged, _, _ = execute(results_override=[_result_row(bad, "PASS"), _result_row(bad, "FAIL")],
                                    timeout_after_report=True)
        assert run.status == "FAIL", run.notes
        assert [row["verdict"] for row in merged["results"] if row["id"] == bad] == ["FAIL"]

        # 真實的逾時同時用完共用期限：其餘案不執行，run_side 的期限檢查照樣保留 FAIL。
        env.engine.by_case.clear()
        env.engine.set_case(bad, verdicts={bad: "FAIL"}, timeout_after_report=True)
        now = [0.0]

        def exhaust(record: dict[str, Any]) -> None:
            if record["only"] == bad:
                now[0] = float(m.suite.timeout_s) + 1.0

        env.engine.after_call = exhaust
        run, calls = _run_calls(env, "B", round=next(rounds), m=m, clock=lambda: now[0])
        assert _requested_ids(calls) == [before, bad], run.notes
        assert run.status == "FAIL", run.notes
        assert _timeout_note(bad) in run.notes and _timeout_note(after) in run.notes, run.notes
        assert _has(run, "suite timeout ("), run.notes
        merged = f23.read_json(Path(run.report_dir) / "realhw" / "report.json")
        assert [(row["id"], row["verdict"]) for row in merged["results"]] == [(before, "PASS"), (bad, "FAIL")]

    elif report == "pass_report":
        for verdict in ("PASS", "SKIP"):
            run, merged, _, _ = execute(verdicts={bad: verdict}, timeout_after_report=True)
            assert_not_merged(run, merged, verdict)
            assert _verify(env, "B", run, m) == [], verdict  # 身分列用實際量測值

    elif report == "invalid_report":
        defects: tuple[tuple[str, dict[str, Any], str, bool], ...] = (
            # （缺陷, 引擎行為, 照平常核對會留的說明, 身分列是否有量測值）
            ("format", {"raw_report": "{不是 JSON\n"}, SKIPPED_BY_TIMEOUT_NOTE, False),
            ("unrequested id", {"results_override": [_result_row(bad, "FAIL"), _result_row("p0-cmd-async", "PASS")]},
             UNREQUESTED_NOTE, True),
            ("missing id", {"results_override": [{"verdict": "FAIL"}]}, "report results are invalid", True),
            ("unknown verdict", {"results_override": [_result_row(bad, "BOGUS")]},
             "report verdict is missing or unknown", True),
        )
        for name, behavior, note, measured in defects:
            run, merged, _, _ = execute(timeout_after_report=True, **behavior)
            assert_not_merged(run, merged, name)
            assert _has(run, note), (name, run.notes)
            assert (_verify(env, "B", run, m) == []) is measured, name

    else:
        run, merged, record, _ = execute(timed_out=True)
        assert record["files"] == {}
        assert_not_merged(run, merged, report)
        assert "cli not pinned" in _verify(env, "B", run, m)


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_tier_timeout_keeps_verified_fail(tmp_path, layer):
    """R9：單次執行的路徑（L2 ``--case``、L3 ``--tier``）也一樣——逾時但已有可核對的 FAIL 時本側 FAIL、
    報告與身分保留；逾時而非可核對的 FAIL 時本側 INFRA，報告不列為有效輸入（``report_path`` 為 None）。"""
    env = _env(tmp_path, layer)
    failing = SINGLE_CASE[layer]
    report_path = f"{REPORT_SUBDIR[layer]}/report.json"
    rounds = iter(range(1, 20))

    def execute(*, exhaust: bool = False, **behavior: Any) -> tuple[Any, bytes | None]:
        """回傳（結果, 引擎寫出的 report.json 位元組；沒寫時 None）。"""
        env.engine.by_side.clear()
        env.engine.set("B", **behavior)
        start = len(env.engine.invocations)
        budget = float(env.m.suite.timeout_s)

        def clock() -> float:
            # ``exhaust``：引擎一被呼叫就超過共用期限（真實逾時的情形）。
            return budget + 1.0 if exhaust and len(env.engine.invocations) > start else 0.0

        run, calls = _run_calls(env, "B", round=next(rounds), clock=clock)
        assert len(calls) == 1, (behavior, run.notes)
        assert _has(run, SKIPPED_BY_TIMEOUT_NOTE), (behavior, run.notes)
        record = env.engine.invocations[-1]
        if layer == "l3":
            return run, record["files"].get("report.json")
        written = record["tp_dirs"][0] / "report.json" if record["tp_dirs"] else None
        return run, written.read_bytes() if written is not None and written.is_file() else None

    for exhaust in (False, True):
        run, original = execute(exhaust=exhaust, verdicts={failing: "FAIL"}, timeout_after_report=True)
        assert run.status == "FAIL", (exhaust, run.notes)
        assert run.identity.get("report_path") == report_path, run.notes
        assert original is not None and (Path(run.report_dir) / report_path).read_bytes() == original
        assert len(_rows(run)) == 1, run.notes
        assert _verify(env, "B", run) == [], exhaust
        assert _has(run, "suite timeout (") is exhaust, run.notes

    for name, behavior in (
        ("PASS", {}),
        ("unrequested id", {"verdicts": {failing: "FAIL"}, "extra_ids": ("p9-unrequested",)}),
    ):
        run, original = execute(timeout_after_report=True, **behavior)
        assert run.status == "INFRA_ERROR", (name, run.notes)
        assert run.identity.get("report_path") is None, (name, run.notes)
        assert original is not None and (Path(run.report_dir) / report_path).read_bytes() == original, name
        assert _verify(env, "B", run) == [], name  # 身分列用實際量測值

    run, original = execute(timed_out=True)
    assert original is None
    assert run.status == "INFRA_ERROR", run.notes
    assert run.identity.get("report_path") is None
    assert _rows(run) == []
    assert all(SKIPPED_BY_TIMEOUT_NOTE in note for note in run.notes), run.notes  # 沒有報告：只有逾時說明


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A1：引擎與 adapter 修正


SERVICE_UNIT = "serialwrap.service"


def _systemctl_probes(run: Any) -> dict[tuple[str, str], dict[str, Any]]:
    """``realhw-run.json`` 記下的 4 筆 systemctl 探測，鍵為（scope, verb）。"""
    record = f23.read_json(Path(run.report_dir) / "realhw-run.json")
    probes = [probe for probe in record["supervision_probes"] if probe["argv"][0] == "systemctl"]
    found = {("user" if "--user" in probe["argv"] else "system", probe["argv"][-2]): probe for probe in probes}
    assert len(probes) == len(found) == 4, record["supervision_probes"]
    assert all(probe["argv"][-1] == SERVICE_UNIT and probe["error"] is None for probe in probes), probes
    return found


@pytest.mark.core_portable
@pytest.mark.parametrize("active_rc", [3, 4], ids=["rc3", "rc4"])
def test_l3_systemd_absent_answers(tmp_path, active_rc):
    """A-1（EN-1，T6-2 L2／L3 接線設計 §2.8、§3.1）：``is-enabled`` rc 4 ``not-found`` 加上 ``is-active`` rc 3 或 4
    ``inactive``（systemd 255 對不存在的 unit 回 4）都代表沒有監管：realhw 呼叫 1 次、``supervisor_absent`` 為真。"""
    env = _single(tmp_path, "l3")
    for scope in ("user", "system"):
        env.runner.systemd[(scope, "is-enabled")] = (4, "not-found\n")
        env.runner.systemd[(scope, "is-active")] = (active_rc, "inactive\n")

    run = env.run("B")

    assert len(_realhw_calls(env)) == 1, run.notes
    assert run.identity.get("supervisor_absent") is True, run.notes
    assert run.status == "PASS", run.notes
    probes = _systemctl_probes(run)
    assert {probes[(scope, "is-active")]["rc"] for scope in ("user", "system")} == {active_rc}


@pytest.mark.core_portable
@pytest.mark.parametrize(
    ("verb", "answer"),
    [
        ("is-active", (4, "active\n")),
        ("is-active", (4, "")),
        ("is-active", (0, "inactive\n")),
        ("is-enabled", None),
    ],
    ids=["active_rc4", "empty_rc4", "inactive_rc0", "enabled_missing"],
)
def test_l3_systemd_other_answers_refused(tmp_path, verb, answer):
    """A-2（EN-1，T6-2 L2／L3 接線設計 §2.8、§3.1）：其他組合一律拒跑（``HARNESS_FAILURE_RETENTION_UNVERIFIED``）。
    只改 system scope 的一個查詢，其餘三個維持「unit 不存在」的回應；``enabled_missing`` 是沒有
    ``is-enabled`` 的 ``not-found`` 證明（替身沒有該鍵時回 rc 1、空輸出），``is-active`` 仍是 ``inactive``。"""
    env = _single(tmp_path, "l3")
    if answer is None:
        del env.runner.systemd[("system", verb)]
        expected = (env.runner.systemd_default[0], env.runner.systemd_default[1].strip())
    else:
        env.runner.systemd[("system", verb)] = answer
        expected = (answer[0], answer[1].strip())

    run = env.run("B")

    assert run.status == "INFRA_ERROR", run.notes
    assert any(note.startswith(RETENTION_CODE) for note in run.notes), run.notes
    assert _realhw_calls(env) == []
    assert run.identity.get("supervisor_absent") is not True
    probes = _systemctl_probes(run)
    assert (probes[("system", verb)]["rc"], probes[("system", verb)]["answer"]) == expected
    assert [key for key, probe in probes.items() if probe["absent"] is not True] == [("system", verb)], probes
    _assert_dispatched(run, env.m)


def _after_testpilot(env: f23.L23AbEnv, monkeypatch: Any, hook: Any) -> list[BaseException]:
    """TestPilot 替身寫完報告後，對它建的 ``tp-*`` 目錄再做事。

    adapter 會把引擎呼叫的例外當成啟動失敗，所以 ``hook`` 的例外另外收進回傳清單，由呼叫端核對為空。
    """
    original = env.engine.testpilot
    errors: list[BaseException] = []

    def testpilot(argv: list[str], child_env: Mapping[str, str], *, bytes_output: bool) -> Any:
        result = original(argv, child_env, bytes_output=bytes_output)
        try:
            (tp_dir,) = env.engine.invocations[-1]["tp_dirs"]
            hook(tp_dir)
        except BaseException as exc:
            errors.append(exc)
            raise
        return result

    monkeypatch.setattr(env.engine, "testpilot", testpilot)
    return errors


@pytest.mark.core_portable
def test_l2_copy_omits_links_and_credentials(tmp_path, monkeypatch):
    """A-4（EN-4，T6-2 L2／L3 接線設計 §2.8、§3.1）：報告目錄含 by-id 連結、FIFO、``creds.env`` 時，副本都沒有；
    ``regression-run.json`` 的 ``omitted_entries`` 恰好 3 筆（``path`` 為相對路徑、``kind`` 為種類），不含連結目標
    與檔案內容；判定不變；複製出來的目錄交給 ``ab_runner._output_files`` 列冊沒有錯誤。

    Windows 沒有 FIFO，以另一個懸空連結代替，仍是 3 筆。
    """
    from tools.stage3 import ab_runner

    env = _single(tmp_path, "l2")
    target_content = "sw-fake-link-target-content-7f3a"
    password = "sw-fake-password-91c2"
    device = tmp_path / "sw-fake-tty-target-5b1e"
    device.write_text(target_content, encoding="utf-8")
    case_dir = Path(REG_PLAIN)
    link_rel = (case_dir / "byid" / "usb-Fake_Device-if00").as_posix()
    fifo_rel = (case_dir / "ta" / "events.fifo").as_posix()
    creds_rel = (case_dir / "creds.env").as_posix()
    # 對照：只有這三種要略過；一般檔（含名稱相近的 ``creds-source.txt``）照常複製。
    kept_rel = ["report.json", (case_dir / "evidence.log").as_posix(), (case_dir / "creds-source.txt").as_posix()]

    def add_entries(tp_dir: Path) -> None:
        (tp_dir / link_rel).parent.mkdir(parents=True)
        os.symlink(device, tp_dir / link_rel)
        (tp_dir / fifo_rel).parent.mkdir(parents=True)
        if hasattr(os, "mkfifo"):
            os.mkfifo(tp_dir / fifo_rel)
        else:
            os.symlink(tp_dir / "sw-absent", tp_dir / fifo_rel)
        (tp_dir / creds_rel).write_text(f"SW_USER=fake\nSW_PASS={password}\n", encoding="utf-8")
        (tp_dir / case_dir / "creds-source.txt").write_text("已取得帳密（脫敏）\n", encoding="utf-8")

    errors = _after_testpilot(env, monkeypatch, add_entries)

    run = env.run("B")

    assert errors == []
    report_dir = Path(run.report_dir).resolve()
    copied = report_dir / "testpilot"
    inventory_notes: list[str] = []
    files, inventory_error = ab_runner._output_files(report_dir, inventory_notes, required_paths=[])
    record_text = (report_dir / "regression-run.json").read_text(encoding="utf-8")
    omitted = json.loads(record_text).get("omitted_entries") or []
    copied_bytes = b"".join(
        path.read_bytes() for path in sorted(copied.rglob("*")) if not path.is_symlink() and path.is_file())
    listed = {item["path"] for item in files}
    observed = {
        "status": run.status,
        "report_path": run.identity.get("report_path"),
        "present_in_copy": [name for name in (link_rel, fifo_rel, creds_rel) if os.path.lexists(copied / name)],
        "kept_in_copy": [name for name in kept_rel if (copied / name).is_file()],
        "omitted_paths": sorted(str(entry.get("path")).replace("\\", "/") for entry in omitted),
        "leaked_into_record": [text for text in (device.name, target_content, password) if text in record_text],
        "leaked_into_copy": [text for text in (target_content, password) if text.encode("utf-8") in copied_bytes],
        "inventory_error": inventory_error,
        "inventory_notes": inventory_notes,
        "kept_in_inventory": [name for name in kept_rel if f"testpilot/{name}" in listed],
    }
    assert observed == {
        "status": "PASS",
        "report_path": "testpilot/report.json",
        "present_in_copy": [],
        "kept_in_copy": kept_rel,
        "omitted_paths": sorted([link_rel, fifo_rel, creds_rel]),
        "leaked_into_record": [],
        "leaked_into_copy": [],
        "inventory_error": False,
        "inventory_notes": [],
        "kept_in_inventory": kept_rel,
    }, run.notes
    kinds = {str(entry["path"]).replace("\\", "/"): entry.get("kind") for entry in omitted}
    assert all(isinstance(kind, str) and kind for kind in kinds.values()), omitted
    if hasattr(os, "mkfifo"):
        assert kinds[link_rel] != kinds[fifo_rel], omitted


@pytest.mark.core_portable
@pytest.mark.parametrize("name", ["creds.env", "CREDS.ENV", "Creds.Env"])
def test_l2_copy_omits_credentials_regardless_of_case(tmp_path, name):
    """EN-4：Windows 的檔名不分大小寫，``CREDS.ENV`` 與 ``creds.env`` 是同一個檔，任何大小寫的帳密檔都不得複製。

    對照：名稱只是相近的一般檔（``creds.env.txt``）照常複製。
    """
    from tools.stage3.suites import l2_regression

    source = tmp_path / "source"
    (source / "case").mkdir(parents=True)
    (source / "case" / name).write_text("SW_PASS=sw-fake-password-91c2\n", encoding="utf-8")
    (source / "case" / "creds.env.txt").write_text("脫敏\n", encoding="utf-8")
    omitted: list[dict[str, str]] = []

    l2_regression._copy_report(source, tmp_path / "copy", omitted)

    copied = sorted(path.name for path in (tmp_path / "copy").rglob("*") if path.is_file())
    assert copied == ["creds.env.txt"]
    assert [(entry["path"].replace("\\", "/"), entry["kind"]) for entry in omitted] == [(f"case/{name}", "credentials")]


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A2：不得動 Windows 端


# 參數級平台 marker 放在模組層清單：直接寫在 parametrize 裡，稽核會把兩個平台 marker 併到每一項。
_WINDOWS_RELEASE_SCOPES = [
    pytest.param("template", id="template", marks=pytest.mark.core_portable),
    pytest.param("case", id="case", marks=pytest.mark.posix_only),
]


@pytest.mark.parametrize("scope", _WINDOWS_RELEASE_SCOPES)
def test_stage3_never_releases_windows_device(tmp_path, monkeypatch, scope):
    """A-12（UB-4，T6-2 L2／L3 接線設計 §2.9、§3.1）：Stage 3 沒有 Windows 端的自動救援。

    ``template``：L3 模板的 ``win_serialwrap_exe`` 不是空字串 → adapter 拒跑，realhw 未呼叫。
    ``case``：``win_serialwrap_exe`` 為空而 usbipd attach 一直失敗 → FAIL，Windows 端命令 0 次。"""
    if scope == "template":
        env = _single(tmp_path, "l3")
        doc = _template_doc("l3")
        doc["win_serialwrap_exe"] = "/nonexistent/win/serialwrap.exe"
        m = f23.with_template(env.m, doc)

        run = env.run("B", m=m)

        assert run.status == "INFRA_ERROR", run.notes
        assert _realhw_calls(env) == []
        _assert_dispatched(run, m)
        return

    import fakes_usbipd as fu
    from realhw import drivers
    from realhw.cases import p1_hotplug

    bench = fu.FakeBench(tmp_path / "bench").install(monkeypatch)
    bench.attach_rcs = [1, 1, 1]
    cfg = bench.cfg(stage3=True)
    assert cfg["win_serialwrap_exe"] == ""
    windows_calls: list[str] = []
    for method in ("held_devices", "release", "run"):
        monkeypatch.setattr(drivers.WinSwCli, method,
                            lambda _self, *args, _method=method, **_kwargs: windows_calls.append(_method) or {})

    result = p1_hotplug.p1_hp_cycle(bench.ctx(cfg))

    assert (result.verdict, result.category, result.reason_code) == ("FAIL", "environment", "usbipd_device_lost")
    assert bench.of("attach") == ["8-2"] * 3
    assert windows_calls == []


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR E：引擎呼叫的收尾選項


@pytest.mark.core_portable
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_engine_call_options(tmp_path, layer):
    """E-8（EN-6、LK-3，T6-2 L2／L3 接線設計 §2.8、§2.3、§3.5）。

    引擎（TestPilot、realhw）那一次呼叫帶 ``stop_grace_s=120`` 與 bench 鎖的描述子（取自實例環境
    ``SW_STAGE3_BENCH_LOCK_FD``）；監管探測、git、docker 等探測命令一律不帶。沒有這個環境變數時只帶寬限，不傳描述子
    （只有引擎那一次呼叫真的傳入描述子，其他呼叫不得外流）。

    攔截點：替身 runner 記錄每次呼叫收到的 ``stop_grace_s``／``pass_fds``（``fakes_suites.SuitesRunner``）；``no_real_processes``
    保證 adapter 沒有繞過注入的 ``run`` 去真的啟動程序。"""
    lock = os.open(tmp_path / "bench.lock", os.O_RDWR | os.O_CREAT)
    try:
        env = _single(tmp_path, layer, name="locked")
        env.add_instance_env("A", {"SW_STAGE3_BENCH_LOCK_FD": str(lock)})
        env.run("A")
        engine = env.runner.engine_calls()
        assert engine, "引擎沒有被呼叫"
        for call in engine:
            options = call.get("options") or {}
            assert options.get("stop_grace_s") == 120, call["argv"]
            assert tuple(options.get("pass_fds", ())) == (lock,), call["argv"]
        probes = [call for call in env.runner.calls if call["kind"] not in {"testpilot", "realhw"}]
        if layer == "l3":
            assert env.runner.supervisor_calls(), "L3 的監管探測沒有被呼叫"
        for call in probes:
            assert not call.get("options"), (call["kind"], call["argv"])

        bare = _single(tmp_path, layer, name="bare")
        bare.run("A")
        engine = bare.runner.engine_calls()
        assert engine, "引擎沒有被呼叫"
        for call in engine:
            options = call.get("options") or {}
            assert options.get("stop_grace_s") == 120, call["argv"]
            assert not options.get("pass_fds"), call["argv"]
    finally:
        os.close(lock)
