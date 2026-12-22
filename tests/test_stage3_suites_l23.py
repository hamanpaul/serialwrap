"""P9-T5B 子 PR 5B-3：L2（TestPilot regression）與 L3（realhw）suite adapter 的替身驅動紅燈測試。

依據 design-5b3-t16a §3.1～§3.3（L23-*、L2-*、L3-*）、§5.2 情況表 SL 列，以及 §12 定稿後裁定（C-33）；
Stage 3 處置表機制設計 r4 §6.2 改寫 L23-5：daemon implementation 改由共用分類器 ``daemon_identity.classify`` 判定，
兩側都依本側 manifest 宣告比對（C-23 擴充參數、C-34）。
- 每個測試都經正式的 ``tools.stage3.suites.run_side``（或在 C-05 直接呼叫 adapter），引擎、監管探測與
  CLI 一律由 ``fakes_suites_l23`` 的替身回應；``no_real_processes`` 確保不會真的執行 testpilot、realhw、
  systemctl、schtasks 或 git。
- ``fakes_suites.ab_env(layer="l2"|"l3")`` 只在本檔 autouse fixture 的註冊 context 內可用（U10）。
- 規則中寫死的受控字串照設計斷言；設計未寫死的字串不猜，只斷言狀態、呼叫次數與 ``endpoints.json``。

本檔為 core_portable：Linux 與 Windows CI 都會執行；只用替身與暫存檔。
"""
from __future__ import annotations

import copy
import dataclasses
import importlib
import json
import re
import shutil
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

import pytest
import yaml

import fakes_suites as fs
import fakes_suites_l23 as f23
from tools.stage3 import ab_manifest, daemon_identity, required_cases
from tools.stage3.ab_verdict import compare_l2_reports

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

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


def test_l23_unrequested_case_in_report(tmp_path):
    """C-08（L23-8）：報告出現未要求的案例 id → INFRA，notes 含 ``report contains unrequested case``。"""
    env = _single(tmp_path, "l2")
    env.engine.set(extra_ids=(REG_PLAIN_2,))

    run = env.run("B")

    assert len(_testpilot_calls(env)) == 1
    assert run.status == "INFRA_ERROR"
    assert _has(run, "report contains unrequested case"), run.notes
    _assert_dispatched(run, env.m)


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


def test_l3_unknown_tier_rejected(tmp_path):
    """C-11（L3-1）：tier 含 p0／p1／remote 以外的名稱 → INFRA ``unknown realhw tier``，realhw 未呼叫。"""
    env = _env(tmp_path, "l3")
    m = f23.with_suite(env.m, tier="p0,p9")

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert _has(run, "unknown realhw tier"), run.notes
    assert _realhw_calls(env) == []
    _assert_dispatched(run, m)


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


def test_l3_unpinned_cli_mismatch(tmp_path):
    """C-19（L23-4）：``meta.cli_identity.pinned=false`` → ``verify_run_identity`` 含 ``cli not pinned``。"""
    env = _single(tmp_path, "l3")
    env.engine.set(meta_patch=lambda meta: meta["cli_identity"].__setitem__("pinned", False))

    run = env.run("B")

    assert len(_rows(run)) == 1, run.notes
    assert _rows(run)[0]["cli_identity"]["pinned"] is False
    assert "cli not pinned" in _verify(env, "B", run)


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


def test_l23_context_mismatch_detects_wrong_report(tmp_path):
    """C-25（L2-3 第二道確認）：新 tp-* 是另一次執行留下的（stage3_context 不同）→ ``run context mismatch``。"""
    env = _single(tmp_path, "l2")
    other = dict(env.m.candidate_context_doc)
    other["run_id"] = "other-run-left-behind"
    env.engine.set(context={"sha256": "f" * 64, "context": other})

    run = env.run("B")

    assert len(_rows(run)) == 1, run.notes
    assert "run context mismatch" in _verify(env, "B", run)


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


@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_safety_not_checked_noted(tmp_path, layer):
    """C-27（L23-10、D7 (a)）：``meta.safety.checked=false`` → notes 記 ``<layer> safety not checked (s3:32)``，不因此 INFRA。"""
    env = _single(tmp_path, layer)

    run = env.run("B")

    assert f"{layer} safety not checked (s3:32)" in run.notes, run.notes
    assert run.identity.get("safety_checked") is False
    assert run.status == "PASS", run.notes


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
