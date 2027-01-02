"""P9-T5B 子 PR 5B-3 第 2 輪審查的回歸測試（STAGE3-2f0bf34-1、STAGE3-2f0bf34-2）。

- STAGE3-2f0bf34-1（L23-3、L2-1、P-5）：L2 adapter 只覆寫 testbed 的 ``serialwrap_exe``，plugin 的本側
  ``SwCli`` 從 testbed 的 ``endpoint`` 鍵取 explicit endpoint。因此 testbed 模板必須自帶非空、且與
  ``m.endpoint`` 完全相等的 ``endpoint``；缺值或不符時在啟動 TestPilot 之前 INFRA。相符時核對 plugin 依寫出的
  testbed 建出的 ``SwCli`` 實際 argv 帶 ``--endpoint m.endpoint``。
- STAGE3-2f0bf34-2（L23-7、L23-8）：``<runner>-run.json`` 寫入失敗時保留錯誤 note；原本非 FAIL 的結果改為
  INFRA_ERROR，FAIL 保持 FAIL。L2 與 L3 兩個 adapter 都要成立（L3 也包含監管拒跑的早退路徑）。
- STAGE3-8fcc7a4-1（L3-3、U11）：監管探測與引擎共用同一個 suite 期限；每次探測前重算剩餘時間，用完就不再查詢。
- PR 審查（L23-8）：報告結果列的 ``verdict`` 缺漏、型別不符或不在 ``ab_verdict.L2_VERDICTS`` 時，報告視為不可核對，
  不得判 PASS；同一份報告另有 FAIL 列時仍判 FAIL，不得因此降成 INFRA。

全部經正式的 ``tools.stage3.suites.run_side``，引擎、監管探測與 CLI 一律由 ``fakes_suites_l23`` 的替身回應；
``no_real_processes`` 確保不會真的執行 testpilot、realhw、systemctl 或 git。plugin 端只 import
``serialwrap_regression.core``／``preflight``，並以 monkeypatch 取代 ``realhw.drivers._run``，不啟動子程序。

本檔為 core_portable：Linux 與 Windows CI 都會執行；只用替身與暫存檔。
"""
from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import yaml

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_suites as fs
import fakes_suites_l23 as f23

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REG_PLAIN = "f1-limits-queryable"
REALHW_SINGLE = "p0-doctor"
SINGLE_CASE = {"l2": REG_PLAIN, "l3": REALHW_SINGLE}
RUN_RECORD = {"l2": "regression-run.json", "l3": "realhw-run.json"}
RETENTION_CODE = "HARNESS_FAILURE_RETENTION_UNVERIFIED"


@pytest.fixture(autouse=True)
def _l23_fakes_registered():
    """本檔期間把 l2／l3 接進 ``fakes_suites.ab_env``；離開即還原。"""
    with f23.registered():
        yield


def _single(tmp_path: Path, layer: str, **overrides: Any) -> f23.L23AbEnv:
    env = fs.ab_env(tmp_path / "env", layer=layer, case_ids=[SINGLE_CASE[layer]], **overrides)
    assert isinstance(env, f23.L23AbEnv)
    return env


def _has(run: Any, text: str) -> bool:
    return any(text in note for note in run.notes)


def _endpoints(run: Any) -> dict[str, Any]:
    return json.loads((Path(run.report_dir) / "endpoints.json").read_text(encoding="utf-8"))


def _l2_template_doc() -> dict[str, Any]:
    return f23.copy_doc(f23.L2_TEMPLATE_DOC)


# ---------------------------------------------------------------- STAGE3-2f0bf34-1：L2 testbed endpoint


_ENDPOINT_DEFECTS = {
    "missing": ("testbed endpoint not configured", None),
    "blank": ("testbed endpoint not configured", "   "),
    "wrong": ("testbed endpoint differs from the manifest endpoint", "/run/sw-stage3-wrong.sock"),
}


@pytest.mark.parametrize("variant", list(_ENDPOINT_DEFECTS))
def test_l2_testbed_endpoint_must_match_manifest(tmp_path, variant):
    """缺 endpoint、空白或與 ``m.endpoint`` 不符 → INFRA；TestPilot 呼叫 0 次、不寫 testbed，``endpoints.json`` 照寫。"""
    env = _single(tmp_path, "l2")
    expected_note, value = _ENDPOINT_DEFECTS[variant]
    doc = _l2_template_doc()
    if variant == "missing":
        doc.pop("endpoint")
    else:
        doc["endpoint"] = value
    assert doc.get("endpoint") != env.m.endpoint
    m = f23.with_template(env.m, doc)

    run = env.run("B", m=m)

    assert run.status == "INFRA_ERROR"
    assert env.runner.engine_calls() == []
    assert env.runner.of_kind("testpilot") == []
    assert _has(run, expected_note), run.notes
    # 受控字串不含 endpoint 值本身。
    assert not any(isinstance(value, str) and value.strip() and value in note for note in run.notes), run.notes
    assert not (Path(env.instance("B").root) / "testbed.yaml").exists()
    document = _endpoints(run)
    assert document["endpoints"] == [m.endpoint]
    assert document["device_paths"] == []
    assert document["lock_paths"] == []


@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_l2_testbed_endpoint_reaches_plugin_cli(tmp_path, monkeypatch, platform):
    """模板 endpoint 與 ``m.endpoint`` 相符 → 照常執行；plugin 依寫出的 testbed 建出的本側 ``SwCli`` argv 帶 ``--endpoint m.endpoint``。"""
    if platform == "linux":
        env = _single(tmp_path, "l2")
    else:
        # Windows L2 含 windows-native（5B-4 前整體必為 INFRA），只看 regression 子集是否照常交給引擎。
        env = fs.ab_env(tmp_path / "env", layer="l2", platform="windows")
        assert isinstance(env, f23.L23AbEnv)
    m = env.m
    assert m.endpoint == (f23.LINUX_ENDPOINT if platform == "linux" else f23.WINDOWS_ENDPOINT)

    run = env.run("B")

    assert len(env.runner.of_kind("testpilot")) == 1, run.notes
    if platform == "linux":
        assert run.status == "PASS", run.notes
    testbed_path = Path(env.instance("B").root) / "testbed.yaml"
    written = yaml.safe_load(testbed_path.read_text(encoding="utf-8"))
    assert written["endpoint"] == m.endpoint
    side = next(item for item in m.sides if item.label == "B")
    assert written["serialwrap_exe"] == str(side.cli_exe)

    # 產生端：plugin 以 SW_STAGE3_TESTBED 只讀這份 testbed（P-2），本側 SwCli 從其 endpoint 鍵取值（P-5）。
    monkeypatch.syspath_prepend(str(f23.REPO_ROOT / "regression"))
    from realhw import drivers
    from serialwrap_regression import core, preflight as reg_preflight

    calls: list[list[str]] = []

    def fake_run(argv: list[str], timeout: float = 30.0) -> Any:
        calls.append([str(token) for token in argv])
        return SimpleNamespace(stdout='{"ok": true}', stderr="", returncode=0)

    monkeypatch.setattr(drivers, "_run", fake_run)
    cfg = core.load_testbed(testbed_path, exact=True)
    assert reg_preflight.side_endpoint(cfg) == m.endpoint
    exe = str(cfg["serialwrap_exe"])
    reg_preflight._side_cli(drivers, exe, cfg).run("daemon", "status")
    assert calls == [[exe, "--endpoint", m.endpoint, "daemon", "status"]]


# ---------------------------------------------------------------- STAGE3-2f0bf34-2：執行紀錄寫入失敗


def _fail_run_record_writes(monkeypatch: Any, record_name: str) -> list[str]:
    """只讓 ``<runner>-run.json`` 的寫入拋 ``OSError``；``realhw-config.json`` 等其他寫入照常。"""
    from tools.stage3.suites import l23_common

    original = l23_common.write_json
    attempts: list[str] = []

    def write_json(path: Path, value: Any) -> None:
        if Path(path).name == record_name:
            attempts.append(str(path))
            raise OSError(28, "No space left on device")
        original(path, value)

    monkeypatch.setattr(l23_common, "write_json", write_json)
    return attempts


_RECORD_VARIANTS = [
    ("l2", "pass"),
    ("l2", "fail"),
    ("l3", "pass"),
    ("l3", "fail"),
    ("l3", "supervision_refused"),
]


@pytest.mark.parametrize(("layer", "variant"), _RECORD_VARIANTS,
                         ids=[f"{layer}-{variant}" for layer, variant in _RECORD_VARIANTS])
def test_l23_run_record_write_failure(tmp_path, monkeypatch, layer, variant):
    """執行紀錄寫入失敗：保留 ``<record> write failed`` note；非 FAIL → INFRA_ERROR，FAIL 保持 FAIL。"""
    env = _single(tmp_path, layer)
    case_id = SINGLE_CASE[layer]
    if variant == "fail":
        env.engine.set(rc=1, verdicts={case_id: "FAIL"})
    elif variant == "supervision_refused":
        env.runner.supervision_mode = "systemd-user"
    record_name = RUN_RECORD[layer]
    attempts = _fail_run_record_writes(monkeypatch, record_name)

    run = env.run("B")

    assert attempts, "執行紀錄應嘗試寫入（替身未觸發）"
    assert _has(run, f"{record_name} write failed"), run.notes
    assert not (Path(run.report_dir) / record_name).exists()
    if variant == "fail":
        assert len(env.runner.engine_calls()) == 1
        assert run.status == "FAIL", run.notes
    elif variant == "pass":
        assert len(env.runner.engine_calls()) == 1
        assert run.status == "INFRA_ERROR", run.notes
    else:
        assert env.runner.engine_calls() == []
        assert run.status == "INFRA_ERROR", run.notes
        assert _has(run, RETENTION_CODE), run.notes
    assert _endpoints(run)["endpoints"] == [env.m.endpoint]


# ---------------------------------------------------------------- PR 審查：報告 verdict 不合法


VERDICT_NOTE = "report verdict is missing or unknown"
MIXED_CASES = {"l2": (REG_PLAIN, "f8-tty-holders-reported"), "l3": (REALHW_SINGLE, "p0-multiopen")}


@pytest.mark.parametrize("bad", [None, "PASSED", 1], ids=["null", "unknown", "non_string"])
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_report_invalid_verdict_is_not_pass(tmp_path, layer, bad):
    """rc 0 且報告可解析，但唯一一列的 verdict 不合法 → INFRA_ERROR 並留 note，不得判 PASS。"""
    env = _single(tmp_path, layer)
    env.engine.set(rc=0, verdicts={SINGLE_CASE[layer]: bad})

    run = env.run("B")

    assert len(env.runner.engine_calls()) == 1, run.notes
    assert run.status == "INFRA_ERROR", run.notes
    assert _has(run, VERDICT_NOTE), run.notes
    assert _has(run, SINGLE_CASE[layer]), run.notes


@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l23_report_invalid_verdict_keeps_real_fail(tmp_path, layer):
    """同一份報告有一列 FAIL、一列 verdict 不合法 → 仍判 FAIL，note 照留。"""
    failed, malformed = MIXED_CASES[layer]
    # L3 只接受單案或與 tier 完全相同的凍結集合，所以用預設的完整集合；L2 可取子集。
    subset = {"case_ids": [failed, malformed]} if layer == "l2" else {}
    env = fs.ab_env(tmp_path / "env", layer=layer, **subset)
    assert isinstance(env, f23.L23AbEnv)
    env.engine.set(rc=1, verdicts={failed: "FAIL", malformed: None})

    run = env.run("B")

    assert len(env.runner.engine_calls()) == 1, run.notes
    assert run.status == "FAIL", run.notes
    assert _has(run, VERDICT_NOTE), run.notes
    assert _has(run, malformed), run.notes


# ---------------------------------------------------------------- STAGE3-8fcc7a4-1：監管探測共用 suite 期限


def _clock_advanced_by_probes(monkeypatch: Any, env: f23.L23AbEnv, cost: float) -> tuple[Any, list[float]]:
    """回傳（時鐘, 各次監管探測的啟動時刻）；每次監管探測完成後時鐘前進 ``cost`` 秒，其他呼叫不耗時。"""
    now = [0.0]
    starts: list[float] = []
    original = type(env.runner).__call__

    def call(self: Any, argv: Any, **kwargs: Any) -> Any:
        before = len(self.supervisor_calls())
        at = now[0]
        result = original(self, argv, **kwargs)
        if len(self.supervisor_calls()) > before:
            starts.append(at)
            now[0] += cost
        return result

    monkeypatch.setattr(type(env.runner), "__call__", call)
    return (lambda: now[0]), starts


def test_l3_supervision_probes_stop_at_suite_deadline(tmp_path, monkeypatch):
    """預算 10 秒、每次探測耗 9 秒：第 2 次只拿剩餘的 1 秒，期限用完後零新增探測、不執行 realhw。"""
    env = _single(tmp_path, "l3", **{"suite.timeout_s": 10})
    clock, starts = _clock_advanced_by_probes(monkeypatch, env, 9.0)

    run = env.run("B", clock=clock)

    probes = env.runner.supervisor_calls()
    assert starts == [0.0, 9.0], starts
    assert [call["timeout"] for call in probes] == [pytest.approx(10.0), pytest.approx(1.0)]
    assert env.runner.engine_calls() == []
    assert run.status == "INFRA_ERROR", run.notes
    assert _has(run, "case not run after suite timeout"), run.notes
    # 期限用完不等於「查到有監管」：不得記成監管殘留。
    assert not _has(run, RETENTION_CODE), run.notes
    record = json.loads((Path(run.report_dir) / RUN_RECORD["l3"]).read_text(encoding="utf-8"))
    assert len(record["supervision_probes"]) == 2


def test_l3_engine_timeout_excludes_probe_time(tmp_path, monkeypatch):
    """探測總共耗 5 秒、預算 100 秒：五次探測的 timeout 上限仍為 30 秒，引擎的 timeout 恰為剩餘的 95 秒。"""
    env = _single(tmp_path, "l3", **{"suite.timeout_s": 100})
    clock, starts = _clock_advanced_by_probes(monkeypatch, env, 1.0)

    run = env.run("B", clock=clock)

    assert run.status == "PASS", run.notes
    assert starts == [0.0, 1.0, 2.0, 3.0, 4.0]
    assert [call["timeout"] for call in env.runner.supervisor_calls()] == [pytest.approx(30.0)] * 5
    assert [call["timeout"] for call in env.runner.engine_calls()] == [pytest.approx(95.0)]
