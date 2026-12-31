"""DUT 行為模型（dut/model.py、dut/plan.py）失敗測試（P2-T4，TDD 紅燈）。

對應 plan 03-stage0-test-infra.md Task 4 的 T4-1。產品模組尚未實作，因此所有
``uart_stdio_bridge.dut`` 的 import 都放在測試函式內（lazy import），確保 pytest 收集不受影響。
"""
from __future__ import annotations

import ast
import base64
import dataclasses
import json
import re
import subprocess
import sys
import types
from pathlib import Path

import pytest
import yaml

pytestmark = pytest.mark.memory_only

ROOT = Path(__file__).resolve().parents[3]
SRC = ROOT / "tools" / "uart_stdio_bridge" / "src"
DUT_DIR = SRC / "uart_stdio_bridge" / "dut"
GOLDEN = Path(__file__).resolve().parent / "fixtures" / "faketarget_golden"
CASES_DIR = ROOT / "func-test" / "cases"
LEGACY_REV = "93553e6"
LEGACY_PATH = "func-test/lib/fake_target.py"

DEFAULT_BANNER = b"boot done\r\nroot@prplOS:/# "
PROMPT = b"root@prplOS:/# "
FORBIDDEN_IO_MODULES = {"os", "pty", "termios", "select", "socket", "subprocess"}


def _src_on_path() -> None:
    if str(SRC) not in sys.path:
        sys.path.insert(0, str(SRC))


def _load_golden(name: str) -> dict:
    return json.loads((GOLDEN / f"{name}.json").read_text(encoding="utf-8"))


def _data(emits) -> bytes:
    return b"".join(e.data for e in emits)


def _load_legacy_module() -> types.ModuleType:
    """以 git blob 93553e6 於記憶體載入舊版 FakeTarget（不使用 HEAD，不寫暫存檔）。"""
    blob = subprocess.run(
        ["git", "-C", str(ROOT), "show", f"{LEGACY_REV}:{LEGACY_PATH}"],
        check=True,
        capture_output=True,
    ).stdout
    module = types.ModuleType("fake_target_legacy_93553e6")
    module.__file__ = f"<git:{LEGACY_REV}:{LEGACY_PATH}>"
    sys.modules[module.__name__] = module
    exec(compile(blob, module.__file__, "exec"), module.__dict__)  # noqa: S102 - 受控的 git blob
    return module


def _normalize(cfg) -> dict:
    out = {}
    for field in dataclasses.fields(cfg):
        if field.name in ("overrides", "login_steps"):
            continue
        out[field.name] = getattr(cfg, field.name)
    out["overrides"] = {k: dataclasses.asdict(v) for k, v in cfg.overrides.items()}
    out["login_steps"] = [dataclasses.asdict(s) for s in cfg.login_steps]
    return out


def _quiet_cfg(**extra):
    from uart_stdio_bridge.dut.model import TargetConfig

    data = {"noise": {"enabled": False}}
    data.update(extra)
    return TargetConfig.from_yaml(data)


def _noise_cfg(interval_ms: int):
    from uart_stdio_bridge.dut.model import TargetConfig

    return TargetConfig.from_yaml({"noise": {"enabled": True, "interval_ms": interval_ms}})


def _plan(*triggers: dict) -> dict:
    return {"schema_version": "dut-plan.v1", "seed": 1, "triggers": list(triggers)}


def _trigger(tid: str, line: str, action: dict, *, once: bool = True) -> dict:
    return {"id": tid, "line_contains": line, "action": action, "once": once}


def _replay(model, golden: dict) -> bytes:
    """依 golden 的 wait_ms 以虛擬時間重放；回傳所有輸出位元組（含 banner）。"""
    now = 0
    out = _data(model.boot(now))
    for step in golden["steps"]:
        out += _data(model.feed(base64.b64decode(step["input_b64"]), now))
        end = now + step["wait_ms"]
        while (d := model.next_deadline_ms()) is not None and d <= end:
            out += _data(model.poll(d))
        now = end
    return out


def _advance(model, to_ms: int) -> list:
    """處理 to_ms 之前（含）所有到期輸出。"""
    out = []
    while (d := model.next_deadline_ms()) is not None and d <= to_ms:
        out += model.poll(d)
    out += model.poll(to_ms)
    return out


@pytest.mark.parametrize("name", ["default", "login_brcm", "overrides"])
def test_model_matches_faketarget_golden(name):
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, TargetConfig

    g = _load_golden(name)
    cfg = TargetConfig.from_yaml(g["config"])
    expected = b"".join(base64.b64decode(s["output_b64"]) for s in g["steps"])
    banner = cfg.boot_banner.encode("utf-8")
    assert _replay(DutModel(cfg), g) == banner + expected


@pytest.mark.posix_pty  # 舊版模組頂層 import pty，原生 Windows 無法載入
def test_from_yaml_same_semantics_as_legacy():
    _src_on_path()
    from uart_stdio_bridge.dut.model import TargetConfig as NewConfig

    legacy = _load_legacy_module()
    cases = sorted(CASES_DIR.glob("*.yaml"))
    assert len(cases) == 14
    for case in cases:
        target = (yaml.safe_load(case.read_text(encoding="utf-8")) or {}).get("target")
        old = _normalize(legacy.TargetConfig.from_yaml(target))
        new = _normalize(NewConfig.from_yaml(target))
        assert new == old, case.name


def test_json_roundtrip():
    _src_on_path()
    from uart_stdio_bridge.dut.model import TargetConfig

    for name in ("default", "login_brcm", "overrides"):
        cfg = TargetConfig.from_yaml(_load_golden(name)["config"])
        assert TargetConfig.from_json(cfg.to_json()) == cfg, name


def test_delay_serializes_following_outputs():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel

    cfg = _quiet_cfg(commands={"overrides": {"slow": {"response": "S\r\n# ", "delay_ms": 700}}})
    m = DutModel(cfg)
    m.boot(0)
    assert m.feed(b"slow\n\n", 0) == []
    assert m.poll(699) == []
    out = m.poll(700)
    assert [e.data for e in out] == [b"S\r\n# ", b"# "]
    assert [e.at_ms for e in out] == [700, 700]


def test_pause_delays_commands_not_login():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel

    cfg = _quiet_cfg(
        login_steps=[
            {"expect": "admin", "respond": "\r\nPassword: "},
            {"expect": "pw", "respond": "\r\nroot@x:/# "},
        ]
    )
    m = DutModel(cfg)
    m.boot(0)
    m.pause_responding(0, 1000)
    login = m.feed(b"admin\n", 0) + m.feed(b"pw\n", 0)
    assert [(e.at_ms, e.data) for e in login] == [(0, b"\r\nPassword: "), (0, b"\r\nroot@x:/# ")]
    cmd = m.feed(b"ls\n", 0) + m.poll(1000)
    resp = [e for e in cmd if e.data.startswith(b"EXEC:ls")]
    assert len(resp) == 1
    assert resp[0].at_ms == 1000


def test_pause_capped_at_30s():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel

    m = DutModel(_quiet_cfg())
    m.boot(0)
    m.pause_responding(0, 60000)
    assert m.feed(b"ls\n", 0) == []
    assert m.poll(29_999) == []
    resp = [e for e in m.poll(30000) if e.kind == "response"]
    assert [e.at_ms for e in resp] == [30000]


def test_noise_ticks_and_pause():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel

    m = DutModel(_noise_cfg(50))
    boot = m.boot(0)
    assert _data([e for e in boot if e.kind == "banner"]) == DEFAULT_BANNER
    noise_at_boot = [(e.at_ms, e.data) for e in boot if e.kind == "noise"]
    assert noise_at_boot == [(0, b"KDBG:tick:1\r\n")]
    assert [(e.at_ms, e.data) for e in m.poll(50) if e.kind == "noise"] == [(50, b"KDBG:tick:2\r\n")]
    m.pause_responding(60, 100)
    for t in range(100, 160):
        assert [e for e in m.poll(t) if e.kind == "noise"] == [], t
    resumed = [(e.at_ms, e.data) for e in m.poll(160) if e.kind == "noise"]
    assert resumed == [(160, b"KDBG:tick:3\r\n")]
    after = [(e.at_ms, e.data) for e in m.poll(210) if e.kind == "noise"]
    assert after == [(210, b"KDBG:tick:4\r\n")]


def test_model_matches_noise_golden():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, TargetConfig

    g = _load_golden("noise")
    model = DutModel(TargetConfig.from_yaml(g["config"]))
    emits = list(model.boot(0))
    now = 0
    for step in g["steps"]:
        if "pre_pause_s" in step:
            model.pause_responding(now, round(step["pre_pause_s"] * 1000))
        now += step.get("pre_wait_ms", 0)
        emits += _advance(model, now)
        emits += model.feed(base64.b64decode(step["input_b64"]), now)
        now += step["wait_ms"]
        emits += _advance(model, now)

    expected_cmd = b"".join(base64.b64decode(s["output_b64"]) for s in g["steps"])
    cmd = b"".join(e.data for e in emits if e.kind not in ("banner", "noise"))
    assert cmd == expected_cmd

    horizon = g["total_ms"] - 100
    model_noise = [
        (e.at_ms, int(re.search(rb"tick:(\d+)", e.data).group(1)))
        for e in emits
        if e.kind == "noise"
    ]
    golden_noise = [(n["t_ms"], n["tick"]) for n in g["noise"]]
    model_noise = [x for x in model_noise if x[0] < horizon]
    golden_noise = [x for x in golden_noise if x[0] < horizon]
    assert len(golden_noise) >= 5
    assert [tick for _, tick in model_noise] == [tick for _, tick in golden_noise]
    for (model_at, _), (golden_at, _) in zip(model_noise, golden_noise):
        assert abs(model_at - golden_at) <= 60


def test_half_prompt_trigger():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    inject = b"\x1b[32m"
    plan = _plan(
        _trigger(
            "L15_HALF",
            "L15_HALF",
            {
                "kind": "half_prompt",
                "split_at": 5,
                "gap_ms": 800,
                "inject_b64": base64.b64encode(inject).decode("ascii"),
            },
        )
    )
    m = DutModel(_quiet_cfg(), ScenarioPlan.from_json(plan))
    m.boot(0)
    body = b"EXEC:L15_HALF\r\nRESULT:L15_HALF:OK\r\n"
    immediate = _data(m.feed(b"L15_HALF\n", 0))
    assert PROMPT[5:] not in immediate
    assert _data(m.poll(799)) == b""
    late = _data(m.poll(800))
    assert late == PROMPT[5:]
    assert immediate + late == body + inject + PROMPT


def test_silent_trigger():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    plan = _plan(_trigger("L15_SILENT", "L15_SILENT", {"kind": "silent"}))
    m = DutModel(_quiet_cfg(), ScenarioPlan.from_json(plan))
    m.boot(0)
    assert m.feed(b"L15_SILENT\n", 0) == []
    for t in (1000, 5000, 10_000):
        assert m.poll(t) == []
    out = m.feed(b"ls\n", 10_000)
    assert _data(out) == b"EXEC:ls\r\nRESULT:ls:OK\r\nroot@prplOS:/# "


def test_logical_reboot_generation():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    plan = _plan(
        _trigger(
            "reboot",
            "reboot",
            {"kind": "logical_reboot", "banner_delay_ms": 500, "pre_text": "BOOTING\r\n"},
        )
    )
    cfg = _quiet_cfg(commands={"overrides": {"ls": {"response": "EXEC\r\ncustom# "}}})
    m = DutModel(cfg, ScenarioPlan.from_json(plan))
    m.boot(0)
    assert m.generation == 1
    m.feed(b"ls\n", 0)  # 動態 prompt 變為 custom#
    immediate = _data(m.feed(b"reboot\n", 0))
    assert b"BOOTING\r\n" in immediate
    assert m.generation == 2
    assert _data(m.poll(499)) == b""
    assert _data(m.poll(500)) == DEFAULT_BANNER
    assert _data(m.feed(b"\n", 500)) == PROMPT


def test_flood_exact_length_bounded_chunks():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    plan = _plan(_trigger("flood", "flood", {"kind": "flood", "bytes": 200_000, "line": "FLOOD{n}\r\n"}))
    m = DutModel(_quiet_cfg(), ScenarioPlan.from_json(plan))
    m.boot(0)
    emits = list(m.feed(b"flood\n", 0))
    for _ in range(100_000):
        d = m.next_deadline_ms()
        if d is None:
            break
        emits += m.poll(d)
    flood = [e.data for e in emits if e.kind == "flood"]
    assert sum(len(c) for c in flood) == 200_000
    assert max(len(c) for c in flood) <= 65536
    assert b"".join(flood).startswith(b"FLOOD")


def test_stop_stdin_and_resume():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    plan = _plan(_trigger("stopin", "stopin", {"kind": "stop_stdin", "resume_after_ms": 1000}))
    m = DutModel(_quiet_cfg(), ScenarioPlan.from_json(plan))
    m.boot(0)
    m.feed(b"stopin\n", 0)
    assert m.stdin_paused is True
    m.poll(999)
    assert m.stdin_paused is True
    m.poll(1000)
    assert m.stdin_paused is False


def test_control_ack_shapes():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel

    m = DutModel(_quiet_cfg())
    m.boot(0)
    emits, ack = m.apply_control({"id": "a", "action": "emit", "payload_b64": "AP8="}, 0)
    assert [e.data for e in emits] == [b"\x00\xff"]
    assert set(ack) == {"id", "ok", "generation", "t_ms"}
    assert ack["id"] == "a"
    assert ack["ok"] is True
    assert ack["generation"] == 1
    assert isinstance(ack["t_ms"], int)

    emits, ack = m.apply_control({"id": "b", "action": "no_such_action"}, 0)
    assert emits == []
    assert ack["id"] == "b"
    assert ack["ok"] is False
    assert ack["error"] == "unknown_action"


def test_feed_preserves_serial_order_with_prior_delayed_emit():
    _src_on_path()
    from uart_stdio_bridge.dut.model import CommandOverride, DutModel, TargetConfig

    cfg = TargetConfig(
        noise_enabled=False,
        overrides={"slow": CommandOverride(response="SLOW\r\n# ", delay_ms=700)},
    )
    model = DutModel(cfg)
    model.boot(0)

    # t=0 feed "slow\n"，因 delay_ms=700 進入 heap，feed 回傳空
    assert model.feed(b"slow\n", 0) == []

    # t=700 feed "ls\n"，無中介 poll
    # 預期返回的 emits 必須先是 SLOW，再是 ls 回應
    emits = model.feed(b"ls\n", 700)
    out = _data(emits)
    slow_idx = out.find(b"SLOW")
    ls_idx = out.find(b"EXEC:ls")
    assert slow_idx != -1, "必須包含 slow 回應"
    assert ls_idx != -1, "必須包含 ls 回應"
    assert slow_idx < ls_idx, f"slow 必須先於 ls 輸出: {out!r}"


def test_stop_stdin_does_not_consume_subsequent_commands_in_same_chunk():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, TargetConfig
    from uart_stdio_bridge.dut.plan import ScenarioPlan, Trigger

    plan = ScenarioPlan(
        seed=1,
        triggers=(
            Trigger(
                id="stop",
                line_contains="STOP",
                action={"kind": "stop_stdin", "resume_after_ms": None},
            ),
        ),
    )
    cfg = TargetConfig(noise_enabled=False)
    model = DutModel(cfg, plan=plan)
    model.boot(0)

    # 同一 chunk 包含 STOP 與後續命令 ls 與 pwd
    emits = model.feed(b"STOP\nls\npwd\n", 0)
    assert model.stdin_paused is True
    # 只有 STOP 會被執行，ls 與 pwd 必須保留在 _buf 且不得被執行
    out = _data(emits)
    assert b"EXEC:STOP" in out or b"RESULT:STOP" in out
    assert b"EXEC:ls" not in out
    assert b"EXEC:pwd" not in out

    # poll 期間亦不得輸出 ls 或 pwd
    poll_emits = model.poll(100)
    assert b"EXEC:ls" not in _data(poll_emits)

    # 透過 apply_control resume 後，排隊的命令方才被執行
    res_emits, ack = model.apply_control({"action": "stdin_resume"}, 200)
    assert ack["ok"] is True
    assert model.stdin_paused is False
    res_out = _data(res_emits)
    assert b"EXEC:ls" in res_out
    assert b"EXEC:pwd" in res_out


def test_pause_queued_commands_serialized():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, TargetConfig

    cfg = TargetConfig(noise_enabled=False)
    model = DutModel(cfg)
    model.boot(0)

    # 暫停 60 秒（上限為 30 秒/命令）
    model.pause_responding(0, 60000)

    # 在 t=0 送入兩個命令
    emits1 = model.feed(b"cmd1\n", 0)
    emits2 = model.feed(b"cmd2\n", 0)
    assert emits1 == []
    assert emits2 == []

    # t=30000 時 cmd1 到期，cmd2 應在 60000
    p1 = model.poll(30000)
    out1 = _data(p1)
    assert b"EXEC:cmd1" in out1
    assert b"EXEC:cmd2" not in out1

    p2 = model.poll(60000)
    out2 = _data(p2)
    assert b"EXEC:cmd2" in out2


def test_logical_reboot_clears_old_generation_state():
    _src_on_path()
    from uart_stdio_bridge.dut.model import CommandOverride, DutModel, TargetConfig

    cfg = TargetConfig(
        noise_enabled=False,
        overrides={"slow": CommandOverride(response="STALE-RESP\r\n# ", delay_ms=700)},
    )
    model = DutModel(cfg)
    model.boot(0)

    model.feed(b"slow\n", 0)
    # 在 50 ms 觸發 logical_reboot
    reboot_emits = model.logical_reboot(50, banner_delay_ms=100, pre_text="REBOOT\r\n")
    assert b"REBOOT\r\n" in _data(reboot_emits)
    assert model.generation == 2

    # 在 150 ms 收到 banner
    banner_emits = model.poll(150)
    assert cfg.boot_banner.encode("utf-8") in _data(banner_emits)

    # 到達 700 ms 時，先前的 slow 回應不得出現
    later_emits = model.poll(750)
    assert b"STALE-RESP" not in _data(later_emits)


def test_scenario_plan_validation():
    _src_on_path()
    from uart_stdio_bridge.dut.plan import ScenarioPlan

    # 錯誤的 schema_version
    with pytest.raises(ValueError, match="Unsupported schema_version"):
        ScenarioPlan.from_json({"schema_version": "dut-plan.v2"})

    # 重複的 trigger id
    with pytest.raises(ValueError, match="重複的 trigger id"):
        ScenarioPlan.from_json({
            "schema_version": "dut-plan.v1",
            "triggers": [
                {"id": "t1", "line_contains": "a", "action": {"kind": "silent"}},
                {"id": "t1", "line_contains": "b", "action": {"kind": "silent"}},
            ],
        })

    # 不支援的 action kind
    with pytest.raises(ValueError, match="不支援的 trigger action kind"):
        ScenarioPlan.from_json({
            "schema_version": "dut-plan.v1",
            "triggers": [{"id": "t1", "line_contains": "a", "action": {"kind": "unknown_action"}}],
        })

    # 非法 base64
    with pytest.raises(ValueError, match="合法 Base64"):
        ScenarioPlan.from_json({
            "schema_version": "dut-plan.v1",
            "triggers": [
                {
                    "id": "t1",
                    "line_contains": "a",
                    "action": {"kind": "half_prompt", "split_at": 1, "gap_ms": 1, "inject_b64": "!!!"},
                }
            ],
        })

    # flood 負數 bytes
    with pytest.raises(ValueError, match="flood bytes"):
        ScenarioPlan.from_json({
            "schema_version": "dut-plan.v1",
            "triggers": [
                {"id": "t1", "line_contains": "a", "action": {"kind": "flood", "bytes": 0, "line": "x"}},
            ],
        })


def test_target_config_validation():
    _src_on_path()
    from uart_stdio_bridge.dut.model import TargetConfig

    with pytest.raises(ValueError, match="noise_interval_ms"):
        TargetConfig.from_json({"noise_interval_ms": 0})

    with pytest.raises(ValueError, match="delay_ms"):
        TargetConfig.from_json({"overrides": {"slow": {"delay_ms": -10}}})


def test_apply_control_validation():
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, TargetConfig

    model = DutModel(TargetConfig(noise_enabled=False))
    model.boot(0)

    # 未知 trigger id
    emits, ack = model.apply_control({"id": "1", "action": "set_trigger", "trigger_id": "nonexistent"}, 0)
    assert ack["ok"] is False
    assert ack["error"] == "unknown_trigger"

    # 非法 base64
    emits, ack = model.apply_control({"id": "2", "action": "emit", "payload_b64": "!!!"}, 0)
    assert ack["ok"] is False
    assert ack["error"] == "bad_payload"

    # 非法 duration_ms
    emits, ack = model.apply_control({"id": "3", "action": "pause_responding", "duration_ms": "abc"}, 0)
    assert ack["ok"] is False
    assert ack["error"] == "bad_request"


def test_model_has_no_io_imports():
    for name in ("model.py", "plan.py"):
        tree = ast.parse((DUT_DIR / name).read_text(encoding="utf-8"))
        modules: set[str] = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                modules |= {alias.name.split(".")[0] for alias in node.names}
            elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
                modules.add(node.module.split(".")[0])
        assert not (modules & FORBIDDEN_IO_MODULES), (name, modules & FORBIDDEN_IO_MODULES)


def test_dut_package_self_contained():
    package_prefix = "uart_stdio_bridge.dut"
    files = sorted(DUT_DIR.glob("*.py"))
    assert files, "dut/ 套件尚未存在"
    for path in files:
        tree = ast.parse(path.read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    top = alias.name.split(".")[0]
                    ok = top in sys.stdlib_module_names or alias.name.startswith(package_prefix)
                    assert ok, (path.name, alias.name)
            elif isinstance(node, ast.ImportFrom):
                if node.level > 0:
                    assert node.level == 1, (path.name, node.level)
                    continue
                mod = node.module or ""
                ok = mod.split(".")[0] in sys.stdlib_module_names or mod.startswith(package_prefix)
                assert ok, (path.name, mod)


# ---------------------------------------------------------------------------
# 行尾語意（T6-2 前置）：CR 或 LF 都結束一行，同一次 feed 內相鄰的 CR LF 只算一次。
# ---------------------------------------------------------------------------

_DEFAULT_RESPONSE = "EXEC:{cmd}\r\nRESULT:{cmd}:OK\r\nroot@prplOS:/# "


def _trace(emits) -> list:
    return [(e.at_ms, e.kind, e.data) for e in emits]


def _response(cmd: str) -> bytes:
    return _DEFAULT_RESPONSE.replace("{cmd}", cmd).encode("utf-8")


def _booted_model(plan: dict | None = None, **cfg):
    _src_on_path()
    from uart_stdio_bridge.dut.model import DutModel, ScenarioPlan

    model = DutModel(_quiet_cfg(**cfg), ScenarioPlan.from_json(plan) if plan else None)
    model.boot(0)
    return model


def test_cr_executes_line():
    cr = _trace(_booted_model().feed(b"echo X\r", 0))
    lf = _trace(_booted_model().feed(b"echo X\n", 0))
    assert lf == [(0, "response", _response("echo X"))]
    assert cr == lf


def test_crlf_in_one_feed_counts_once():
    m = _booted_model()
    assert _trace(m.feed(b"echo X\r\n", 0)) == [(0, "response", _response("echo X"))]
    assert _trace(m.feed(b"a\r\nb\r\n", 0)) == [
        (0, "response", _response("a")),
        (0, "response", _response("b")),
    ]


def test_cr_then_lf_in_separate_feeds_count_twice():
    m = _booted_model()
    assert _trace(m.feed(b"echo X\r", 0)) == [(0, "response", _response("echo X"))]
    assert _trace(m.feed(b"\n", 0)) == [(0, "prompt", PROMPT)]


def test_multiple_lines_mixed_terminators():
    m = _booted_model()
    assert [e.data for e in m.feed(b"a\rb\nc\r\nd", 0)] == [
        _response("a"),
        _response("b"),
        _response("c"),
    ]
    assert [e.data for e in m.feed(b"\n", 0)] == [_response("d")]

    # 連續 CR、LF CR、CR CR LF 各是兩次 Enter
    for data in (b"a\r\r", b"a\n\r", b"a\r\r\n", b"a\r\n\r\n"):
        assert [e.data for e in _booted_model().feed(data, 0)] == [_response("a"), PROMPT], data
    # CR 緊接在多位元組 UTF-8 字元之後；字元本身跨兩次 feed
    split = _booted_model()
    assert split.feed(b"echo \xe4\xb8", 0) == []
    assert [e.data for e in split.feed(b"\xad\r", 0)] == [_response("echo 中")]


def test_paused_stdin_keeps_terminator_rules():
    expected = [_response("a"), PROMPT, _response("b")]
    chunks = (b"a\r", b"\n", b"b\r\n")

    running = _booted_model()
    assert [e.data for c in chunks for e in running.feed(c, 0)] == expected

    # 控制通道暫停／恢復
    paused = _booted_model()
    assert paused.apply_control({"id": "p", "action": "stdin_pause"}, 0)[1]["ok"] is True
    for chunk in chunks:
        assert paused.feed(chunk, 0) == []
    emits, ack = paused.apply_control({"id": "r", "action": "stdin_resume"}, 0)
    assert ack["ok"] is True
    assert [e.data for e in emits] == expected

    # 情境觸發暫停、時間到自動恢復；觸發行本身以 CR LF 結尾且後面同一次輸入還有資料
    plan = _plan(_trigger("stop", "STOP", {"kind": "stop_stdin", "resume_after_ms": 100}))
    for first, held, resumed in (
        (b"STOP\r\n", chunks, expected),
        (b"STOP\r\nls\r\n", (), [_response("ls")]),
        (b"STOP\rls\r", (b"\n",), [_response("ls"), PROMPT]),
    ):
        timed = _booted_model(plan)
        assert [e.data for e in timed.feed(first, 0)] == [_response("STOP")], first
        assert timed.stdin_paused is True
        for chunk in held:
            assert timed.feed(chunk, 10) == []
        assert [e.data for e in timed.poll(100)] == resumed, first


def test_login_and_triggers_accept_cr():
    login_steps = [
        {"expect": "admin", "respond": "\r\nPassword: "},
        {"expect": "pw", "respond": "\r\nroot@x:/# "},
    ]
    plan = _plan(
        _trigger("quiet", "QUIET", {"kind": "silent"}),
        _trigger("delay", "DELAY", {"kind": "delay_reply", "delay_ms": 300}),
    )

    def run(end: bytes) -> list:
        m = _booted_model(plan, login_steps=login_steps)
        out = []
        for line in (b"nobody", b"admin", b"pw", b"QUIET", b"DELAY", b""):
            out += m.feed(line + end, 0)
        return _trace(out + m.poll(300))

    lf = run(b"\n")
    assert [data for _, _, data in lf] == [
        b"\r\nroot@prplOS:/# ",
        b"\r\nPassword: ",
        b"\r\nroot@x:/# ",
        _response("DELAY"),
        PROMPT,
    ]
    assert run(b"\r") == lf
    assert run(b"\r\n") == lf


def _lf_only_trace() -> list:
    """只送 LF 的代表性情境：登入、延遲、暫停、各種觸發條件與重開機。"""
    plan = _plan(
        _trigger("delay", "DELAY", {"kind": "delay_reply", "delay_ms": 300}),
        _trigger("half", "HALF", {"kind": "half_prompt", "split_at": 4, "gap_ms": 200, "inject_b64": ""}),
        _trigger("quiet", "QUIET", {"kind": "silent"}),
        _trigger("stop", "STOP", {"kind": "stop_stdin", "resume_after_ms": 500}),
        _trigger("reboot", "REBOOT", {"kind": "logical_reboot", "banner_delay_ms": 100, "pre_text": "BYE\r\n"}),
    )
    m = _booted_model(
        plan,
        login_steps=[
            {"expect": "admin", "respond": "\r\nPassword: "},
            {"expect": "pw", "respond": "\r\nroot@x:/# "},
        ],
        commands={
            "overrides": {"slow": {"response": "S\r\n# ", "delay_ms": 700}, "hang": {"interactive": True}}
        },
    )
    out: list = []

    def step(at_ms: int, data: bytes) -> None:
        out.extend(_advance(m, at_ms))
        out.extend(m.feed(data, at_ms))

    step(0, b"nobody\n")
    step(10, b"admin\n")
    step(20, b"pw\n")
    step(30, b"ls\n\n")
    step(40, b"ec")
    step(50, b"ho hi\n")
    step(60, b"slow\nafter\n")
    step(1000, b"hang\n\n")
    step(1010, b"\xff\xfe\n")
    out.extend(_advance(m, 1020))
    m.pause_responding(1020, 400)
    step(1020, b"paused\n")
    step(1500, b"DELAY\n")
    step(2000, b"HALF\n")
    step(2300, b"QUIET\n")
    step(2400, b"STOP\nqueued\n\n")
    step(2500, b"more\n")
    step(3000, b"REBOOT\n")
    step(3200, b"admin\npw\n")
    step(3300, b"done\n")
    out.extend(_advance(m, 4000))
    assert m.generation == 2
    return _trace(out)


# 由修改前的模型（起點 aad3e217）實跑擷取；(at_ms, kind, data)。
_LF_ONLY_EXPECTED: list = [
    (0, "login", b"\r\nroot@prplOS:/# "),
    (10, "login", b"\r\nPassword: "),
    (20, "login", b"\r\nroot@x:/# "),
    (30, "response", b"EXEC:ls\r\nRESULT:ls:OK\r\nroot@prplOS:/# "),
    (30, "prompt", b"root@prplOS:/# "),
    (50, "response", b"EXEC:echo hi\r\nRESULT:echo hi:OK\r\nroot@prplOS:/# "),
    (760, "response", b"S\r\n# "),
    (760, "response", b"EXEC:after\r\nRESULT:after:OK\r\nroot@prplOS:/# "),
    (1000, "prompt", b"root@prplOS:/# "),
    (1010, "response", b"EXEC:\xef\xbf\xbd\xef\xbf\xbd\r\nRESULT:\xef\xbf\xbd\xef\xbf\xbd:OK\r\nroot@prplOS:/# "),
    (1420, "response", b"EXEC:paused\r\nRESULT:paused:OK\r\nroot@prplOS:/# "),
    (1800, "response", b"EXEC:DELAY\r\nRESULT:DELAY:OK\r\nroot@prplOS:/# "),
    (2000, "response", b"EXEC:HALF\r\nRESULT:HALF:OK\r\nroot"),
    (2200, "response", b"@prplOS:/# "),
    (2400, "response", b"EXEC:STOP\r\nRESULT:STOP:OK\r\nroot@prplOS:/# "),
    (2900, "response", b"EXEC:queued\r\nRESULT:queued:OK\r\nroot@prplOS:/# "),
    (2900, "prompt", b"root@prplOS:/# "),
    (2900, "response", b"EXEC:more\r\nRESULT:more:OK\r\nroot@prplOS:/# "),
    (3000, "reboot", b"BYE\r\n"),
    (3100, "banner", b"boot done\r\nroot@prplOS:/# "),
    (3200, "login", b"\r\nPassword: "),
    (3200, "login", b"\r\nroot@x:/# "),
    (3300, "response", b"EXEC:done\r\nRESULT:done:OK\r\nroot@prplOS:/# "),
]


def test_lf_only_behaviour_unchanged():
    assert _lf_only_trace() == _LF_ONLY_EXPECTED


@pytest.mark.parametrize("default", ["EXEC:{cmd}\r\nRESULT:{cmd}:OK\r\nroot@t:/# ", "{cmd}\r\nroot@t:/# ", "root@t:/# "])
def test_ready_probe_prints_nonce_on_its_own_line_before_prompt(default):
    """ready probe 要像真 shell 一樣執行：nonce 自成一行、在 prompt 之前；其他命令的回應不變。"""
    m = _booted_model(commands={"default": default})

    out = _data(m.feed(b"echo __READY__0a1b2c3d\n", 10)).decode()

    assert out == default.replace("{cmd}", "echo __READY__0a1b2c3d").removesuffix("root@t:/# ") + (
        "__READY__0a1b2c3d\r\nroot@t:/# "
    )
    other = _data(m.feed(b"echo hi\n", 20)).decode()
    assert other == default.replace("{cmd}", "echo hi")


@pytest.mark.parametrize("line", ["echo __READY__", "echo __READY__ab;ls", "echo  __READY__ab", "x echo __READY__ab", "echo __READY__a-b"])
def test_lines_resembling_ready_probe_keep_default_response(line):
    assert _data(_booted_model().feed(line.encode() + b"\n", 10)) == _response(line)


def test_ready_probe_does_not_change_override_or_login_response():
    override = {"overrides": {"echo __READY__ab": {"response": "S\r\n# "}}}
    assert _data(_booted_model(commands=override).feed(b"echo __READY__ab\n", 10)) == b"S\r\n# "

    login = {"boot_banner": "login: ", "login_steps": [{"expect": "root", "respond": "# "}]}
    assert b"\r\n__READY__ab" not in _data(_booted_model(**login).feed(b"echo __READY__ab\n", 10))


def test_half_prompt_trigger_splits_after_ready_nonce():
    plan = {
        "schema_version": "dut-plan.v1",
        "triggers": [{"id": "h", "line_contains": "__READY__", "once": True,
                      "action": {"kind": "half_prompt", "split_at": 4, "gap_ms": 50, "inject_b64": ""}}],
    }
    m = _booted_model(plan)
    first = _data(m.feed(b"echo __READY__ab\n", 10))
    assert first.endswith(b"\r\n__READY__ab\r\n" + PROMPT[:4])
    assert _data(m.poll(60)) == PROMPT[4:]
