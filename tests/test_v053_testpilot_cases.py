"""0.5.3 工作線 A6 的 C1、C2、C3、C5，以及 C4 盤點出的 daemon 重啟／拔插案例。

依據：``docs/rust-refactor/reviews/rulings/v053.md``「TestPilot 與實機案例（A6）」。重開機類的 C4 見
``tests/test_v053_reboot_proof.py``。全部以替身執行，不起 daemon、不碰 tty。
"""
from __future__ import annotations

import base64
import dataclasses
import os
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))
sys.path.insert(0, str(REPO_ROOT / "reliability"))
sys.path.insert(0, str(REPO_ROOT / "tests"))

import fakes_usbipd as fu  # noqa: E402
from realhw import harness, preflight  # noqa: E402
from realhw.cases import longrun, p0, p1_cmd, p1_handoff, p1_hotplug  # noqa: E402,F401
from serialwrap_regression import core as reg_core  # noqa: E402
from serialwrap_regression.cases import f05_console_coexist as f5  # noqa: E402
from serialwrap_regression.cases import f10_device_handoff as f10  # noqa: E402
from sw_core.auth import resolve_session_auth  # noqa: E402
from sw_core.config import load_profiles  # noqa: E402

RESOURCE_AUDIT_WAIVERS = {
    "interactive_desktop": "只驗證案例的能力字串與替身呼叫，未啟動 tmux 或桌面資源",
}


@pytest.fixture
def fake_clock(monkeypatch):
    clock = SimpleNamespace(now=1000.0)

    def sleep(seconds):
        clock.now += max(float(seconds), 0.01)

    monkeypatch.setattr(time, "sleep", sleep)
    monkeypatch.setattr(time, "monotonic", lambda: clock.now)
    clock.sleep = sleep
    return clock


class _Notes:
    def __init__(self) -> None:
        self.texts: dict[str, str] = {}

    def __call__(self, name: str, content: str) -> str:
        self.texts[name] = content
        return name


# ---------------------------------------------------------------- C1：p0-doctor


def _doctor(checks):
    boards = [{"com": "COM0", "serial": "S0"}]
    sw = SimpleNamespace(
        run=lambda *args, **kw: {"ok": True, "checks": checks},
        session=lambda com: {"state": "READY", "device_by_id": "/dev/serial/by-id/usb-x_S0-if00"})
    return p0.p0_doctor(SimpleNamespace(cfg={"boards": boards}, sw=sw, note=_Notes()))


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("checks, verdict, listed", [
    ([{"check": "python", "ok": True}, {"check": "single_daemon", "ok": False, "advisory": True}], "PASS",
     "single_daemon"),
    ([{"check": "python", "ok": True}, {"check": "dialout", "ok": False}], "FAIL", "dialout"),
    ([{"check": "python", "ok": True}, {"check": "dialout", "ok": False, "advisory": False}], "FAIL", "dialout"),
    ([{"check": "a", "ok": False, "advisory": True}, {"check": "dialout", "ok": False}], "FAIL", "dialout"),
    ([{"check": "dialout", "ok": False, "advisory": "yes"}], "FAIL", "dialout"),
    ([], "FAIL", ""),
], ids=["advisory-only", "required", "required-explicit", "both", "advisory-not-bool", "no-checks"])
def test_c1_doctor_advisory(checks, verdict, listed):
    """advisory 為 false：不判失敗但列在結果；非 advisory 為 false 一律 FAIL；一項檢查都沒有不能算通過。"""
    result = _doctor(checks)
    assert result.verdict == verdict, result
    assert listed in result.reason


# ---------------------------------------------------------------- C2：p1-cmd-modes


class _ModesSw:
    """background 命令在輸出到齊之後還會再跑 ``tail_s`` 秒；期間開 interactive 會被 daemon 拒絕。"""

    def __init__(self, clock, *, tail_s: float) -> None:
        self.clock, self.tail_s = clock, tail_s
        self.bg_start: float | None = None
        self.opened_while_running: list[bool] = []
        self.events: list[str] = []

    def _running(self) -> bool:
        return self.bg_start is not None and self.clock.now < self.bg_start + self.tail_s

    def submit_and_wait(self, com, cmd, **_kw):
        return {"status": "done", "stdout": "MODE_LINE"}

    def run(self, *args, **_kw):
        self.clock.sleep(0.1)
        head = args[:2]
        if head == ("cmd", "submit"):
            if "COM9" in args:
                return {"ok": False, "error_code": "SESSION_NOT_FOUND"}
            self.bg_start = self.clock.now
            return {"ok": True, "cmd_id": "bg-1"}
        status = "running" if self._running() else "done"
        if head == ("cmd", "result-tail"):
            return {"ok": True, "chunks": ["BG_1\nBG_2\nBG_3\n"], "next_chunk": 1, "status": status}
        if head == ("cmd", "status"):
            return {"ok": True, "command": {"status": status, "stdout": ""}}
        if head == ("session", "interactive-open"):
            self.events.append("open")
            self.opened_while_running.append(self._running())
            if self._running():
                return {"ok": False, "error_code": "SESSION_BUSY"}
            return {"ok": True, "interactive_id": "ia-1"}
        if head == ("session", "interactive-status"):
            return {"ok": True, "screen": "IA_OK"}
        return {"ok": True}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c2_interactive_opens_after_background_ends(fake_clock):
    """三個 marker 都到了，但背景命令還要 12 秒才結束：要等到終態才開 interactive。"""
    sw = _ModesSw(fake_clock, tail_s=12.0)
    result = p1_cmd.p1_cmd_modes(SimpleNamespace(sw=sw, note=_Notes(), cfg={}))
    assert result.verdict == "PASS", result
    assert sw.opened_while_running == [False]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c2_background_never_ends_is_a_failure(fake_clock):
    """背景命令一直沒有終態：FAIL，不去開 interactive。"""
    sw = _ModesSw(fake_clock, tail_s=1e9)
    result = p1_cmd.p1_cmd_modes(SimpleNamespace(sw=sw, note=_Notes(), cfg={}))
    assert (result.verdict, result.reason_code) == ("FAIL", "background_not_terminal")
    assert sw.events == []


# ---------------------------------------------------------------- C3：f10 交接兩支的 env_file

_USER, _SECRET = "swreg-user-7F3A", "swreg-pass-9C1E"


def _b64_line(text: str) -> str:
    return base64.b64encode(f"{text}\n".encode()).decode()


class _FakeThrowaway:
    """``guards.ThrowawayDaemon`` 替身：照真的那樣把帳密寫進 WAL 與 daemon.log，``start_fails`` 模擬起不來。"""

    seen: list["_FakeThrowaway"] = []
    start_fails = False

    def __init__(self, exe, workdir, by_id_dir, profile_yaml) -> None:
        self.workdir, self.profile = Path(workdir), yaml.safe_load(profile_yaml)
        self._workdir = self.workdir
        self.mode: int | None = None
        type(self).seen.append(self)

    def __enter__(self):
        for sub in ("wal", "profiles"):
            (self.workdir / sub).mkdir(parents=True, exist_ok=True)
        if os.name == "posix":
            self.mode = self.workdir.stat().st_mode & 0o077
        (self.workdir / "wal" / "raw.wal.ndjson").write_text("".join(
            f'{{"seq":{seq},"dir":"TX","payload_b64":"{_b64_line(text)}"}}\n'
            for seq, text in enumerate((_USER, _SECRET), start=1)), encoding="utf-8")
        (self.workdir / "daemon.log").write_text(f"login {_USER} {_SECRET}\n", encoding="utf-8")
        if type(self).start_fails:
            raise RuntimeError(f"throwaway daemon 未在 20s 內就緒（log：{self.workdir}/daemon.log）")
        return self

    def __exit__(self, *_exc) -> None:
        return None


@pytest.fixture
def handoff(tmp_path, monkeypatch):
    """prod profile 放在 ``SERIALWRAP_PROFILE_DIR``；裝置、收回與 throwaway 都是替身。"""
    profile_dir = tmp_path / "profiles"
    profile_dir.mkdir()
    home = tmp_path / "home"
    home.mkdir()
    for path in (profile_dir / "board.env", home / "board.env"):
        path.write_text(f"BOARD_USER={_USER}\nBOARD_PASS={_SECRET}\n", encoding="utf-8")
    monkeypatch.setenv("SERIALWRAP_PROFILE_DIR", str(profile_dir))
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))
    monkeypatch.setattr(f10, "_sandbox_symlink_for_board", lambda board, by_id_dir: "usb-x")
    monkeypatch.setattr(f10, "_reclaim_and_ensure_ready", lambda ctx, com: None)
    monkeypatch.setattr(f10, "_bring_up_ready", lambda ctx, ta, board: ("COM0", None))
    monkeypatch.setattr(os, "geteuid", lambda: 1000, raising=False)
    _FakeThrowaway.seen, _FakeThrowaway.start_fails = [], False
    monkeypatch.setattr(f10.guards, "ThrowawayDaemon", _FakeThrowaway)
    report = tmp_path / "report"
    case_dir = report / "f10-release-drain-receipt"
    case_dir.mkdir(parents=True)

    def note(name, content):
        (case_dir / name).write_text(content, encoding="utf-8")
        return name

    ctx = SimpleNamespace(cfg={"serialwrap_exe": "/opt/x/serialwrap",
                               "boards": [{"com": "COM0", "platform": "prpl", "serial": "S0"}]},
                          case_dir=case_dir, note=note,
                          sw=SimpleNamespace(run=lambda *a, **k: {"ok": True}))

    def write_template(**declared):
        (profile_dir / "default.yaml").write_text(
            yaml.safe_dump({"profiles": {"p": {"platform": "prpl", **declared}}}), encoding="utf-8")

    def write_profile(env_file):
        write_template(user_env="BOARD_USER", pass_env="BOARD_PASS", env_file=env_file)

    return SimpleNamespace(ctx=ctx, write_profile=write_profile, write_template=write_template,
                           profile_dir=profile_dir, home=home, report=report)


def _leaks(root: Path, *texts: str) -> list[str]:
    needles = [_SECRET, _USER, _b64_line(_SECRET), _b64_line(_USER)]
    found = [str(path) for path in root.rglob("*") if path.is_file()
             and any(needle in path.read_text(encoding="utf-8", errors="replace") for needle in needles)]
    return found + [text for text in texts if any(needle in text for needle in needles)]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("declared, base", [("board.env", "profile"), ("./sub/../board.env", "profile"),
                                            ("~/board.env", "home")])
def test_c3_env_file_is_absolute_in_sandbox(handoff, declared, base):
    """sandbox profile 換了目錄，相對的 ``env_file`` 要改寫成 prod profile 所指的那個檔的絕對路徑。"""
    handoff.write_profile(declared)
    result = f10._run_with_handoff(handoff.ctx, "f10-x", lambda *a: f10.CaseResult("PASS"))
    assert result.verdict == "PASS", result
    template = next(iter(_FakeThrowaway.seen[0].profile["profiles"].values()))
    expected = (handoff.profile_dir if base == "profile" else handoff.home) / "board.env"
    assert os.path.isabs(template["env_file"])
    assert os.path.realpath(template["env_file"]) == os.path.realpath(expected)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("outcome", ["ran", "start_failed", "raised"])
def test_c3_credentials_never_reach_the_report(handoff, outcome):
    """throwaway 的 WAL 與 log 會有帳密：不論正常結束、起不來或案例丟例外，報告目錄、判定理由都不得出現。"""
    handoff.write_profile("board.env")
    _FakeThrowaway.start_fails = outcome == "start_failed"

    def body(ctx, ta, com, board):
        if outcome == "raised":
            raise KeyError("cmd_id")
        return f10.CaseResult("PASS")

    texts = []
    try:
        result = f10._run_with_handoff(handoff.ctx, "f10-x", body)
        texts.append(result.reason)
    except KeyError as exc:
        texts.append(repr(exc))
    ta = _FakeThrowaway.seen[0]
    assert _leaks(handoff.report, *texts) == []
    assert not ta.workdir.exists(), "放帳密的暫存目錄用完要刪除"
    if os.name == "posix":
        assert ta.mode == 0


def _sandbox_login(profile: dict, directory: Path) -> tuple[str | None, str | None]:
    """以 daemon 自己的載入與解析規則，算出 sandbox profile 會用哪組帳密登入。"""
    directory.mkdir()
    name = next(iter(profile["profiles"]))
    target = {"act_no": 1, "com": "COM0", "profile": name, "device_by_id": "/dev/serial/by-id/usb-x"}
    (directory / "default.yaml").write_text(yaml.safe_dump({**profile, "targets": [target]}), encoding="utf-8")
    auth, _resolution = resolve_session_auth(load_profiles(str(directory)).profiles[0])
    return auth.username, auth.password


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("declared, login", [
    ({"username_env": "BOARD_USER", "password_env": "BOARD_PASS"}, (_USER, _SECRET)),
    ({"login_env": "BOARD_USER", "pw_env": "BOARD_PASS"}, (_USER, _SECRET)),
    ({"username": _USER}, (_USER, None)),
    ({}, (None, None)),
], ids=["username_env-password_env", "login_env-pw_env", "literal-username", "undeclared"])
def test_c3_workdir_never_lands_in_the_report(handoff, monkeypatch, tmp_path, declared, login):
    """帳密由執行環境提供、profile 用別名鍵或字面帳號：throwaway 照樣登入。

    因此 workdir 不看 template 宣告了什麼，一律在報告目錄外，用完即刪。
    """
    monkeypatch.setenv("BOARD_USER", _USER)
    monkeypatch.setenv("BOARD_PASS", _SECRET)
    handoff.write_template(**declared)
    result = f10._run_with_handoff(handoff.ctx, "f10-x", lambda *a: f10.CaseResult("PASS"))
    assert result.verdict == "PASS", result
    ta = _FakeThrowaway.seen[0]
    assert _sandbox_login(ta.profile, tmp_path / "sandbox") == login
    assert _leaks(handoff.report, result.reason) == []
    assert handoff.report not in ta.workdir.parents
    assert not ta.workdir.exists(), "workdir 用完要刪除"


# ---------------------------------------------------------------- C5：需要兩塊板的案例

_NEED_TWO = {"p1-ho-cycle", "p1-ho-persist", "p1-hp-cycle", "p1-hp-reorder", "lr-mixed"}
_NEED_TWO_REG = {"f6-two-boards-no-starvation", "f10-creds-fixed-then-ready", "f10-unresolved-creds-terminal"}
_ONE_IS_ENOUGH = {"p0-doctor", "p1-cmd-modes", "p1-rst-recover"}
_MESSAGE = "環境不支援：需要兩塊板"
_BOARD = {"com": "COM0", "serial": "S0"}


def _caps(boards):
    return preflight.platform_missing_caps(os_name="posix", frontend_ok=True, which=lambda name: f"/bin/{name}",
                                           cfg={"boards": boards, "serialwrap_exe": sys.executable,
                                                "usbipd_exe": sys.executable, "human_frontend": "tmux"})


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("count", [1, 2])
def test_c5_two_board_cases_are_not_entered_with_one_board(count):
    boards = [dict(_BOARD, com=f"COM{index}") for index in range(count)]
    entered: list[str] = []

    def probe(case):
        return dataclasses.replace(case, run=lambda ctx, id=case.id: entered.append(id)
                                   or harness.CaseResult("PASS"))

    wanted = _NEED_TWO | _ONE_IS_ENOUGH
    cases = [probe(case) for case in harness.REGISTRY if case.id in wanted]
    assert {case.id for case in cases} == wanted
    caps = {key: value for key, value in _caps(boards).items() if key not in ("posix_throwaway_daemon",)}
    ctx = SimpleNamespace(sw=SimpleNamespace(session=lambda com: {"state": "READY"}), report_dir=Path("."),
                          case_dir=Path("."))
    results = {case.id: result for case, (_id, result) in
               zip(cases, harness.run_cases(cases, ctx, boards=[], missing_caps=caps))}
    if count == 2:
        assert set(entered) == wanted
        return
    assert set(entered) == _ONE_IS_ENOUGH
    for case_id in _NEED_TWO:
        assert results[case_id].verdict == "SKIP" and _MESSAGE in results[case_id].reason, results[case_id]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("plugin", ["regression", "reliability"])
def test_c5_plugins_report_the_same_reason(plugin):
    """兩個 plugin 的執行期判定用同一組能力鍵與同一句說明；兩塊板時不受影響。"""
    from serialwrap_reliability import core as rel_core

    if plugin == "regression":
        metas = {case.id: reg_core.case_to_dict(case, {"boards": [_BOARD]})["metadata"]
                 for case in reg_core.load_registry() if case.id in _NEED_TWO_REG}
        assert set(metas) == _NEED_TWO_REG

        def skip(meta, caps):
            return reg_core.runtime_skip(meta, caps, None, allow_destructive=True)
    else:
        metas = {case.id: {"destructive": case.destructive, "requires": list(case.requires)}
                 for case in harness.REGISTRY if case.id in _NEED_TWO}

        def skip(meta, caps):
            return rel_core.runtime_skip(meta, caps, None)

    one, two = _caps([_BOARD]), _caps([_BOARD, dict(_BOARD, com="COM1")])
    for case_id, meta in metas.items():
        verdict = skip(meta, {key: value for key, value in one.items() if key not in two})
        assert verdict is not None and _MESSAGE in verdict[1], (case_id, verdict)
        assert skip(meta, {}) is None


# ---------------------------------------------------------------- C4 盤點：daemon 重啟與拔插


class _HandoffSw:
    def __init__(self) -> None:
        self.states = {"COM0": "READY", "COM1": "READY"}

    def session(self, com):
        return {"com": com, "state": self.states[com]}

    def run(self, *args, **_kw):
        if args[:2] == ("device", "release"):
            self.states["COM1"] = "RELEASED"
        if args[:2] == ("device", "attach"):
            self.states["COM1"] = "READY"
        return {"ok": True}

    def wait_state(self, com, want, *, timeout_s, poll_s=2.0):
        return self.states[com] == want


def _persist(pids):
    remaining = list(pids)
    systemd = SimpleNamespace(restart=lambda: 0,
                              main_pid=lambda: remaining.pop(0) if len(remaining) > 1 else remaining[0])
    ctx = SimpleNamespace(sw=_HandoffSw(), systemd=systemd, note=_Notes(),
                          cfg={"timeouts": {"ready_wait_s": 1, "reboot_wait_s": 1}})
    return p1_handoff.p1_ho_persist(ctx)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_ho_persist_needs_a_new_daemon_process():
    """restart 回 0 但行程沒有換：RELEASED 當然還在，證明不了跨重啟持久 → FAIL。"""
    assert _persist([100, 200]).verdict == "PASS"
    for pids in ([100, 100], [0, 200], [100, 0]):
        result = _persist(pids)
        assert (result.verdict, result.reason_code) == ("FAIL", "systemd_restart_ineffective"), (pids, result)


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("arrange, code", [
    ("none", None), ("restart_noop", "systemd_restart_ineffective"), ("sticky", "hotunplug_not_detected"),
])
def test_hp_reorder_needs_real_unplug_and_restart(tmp_path, monkeypatch, arrange, code):
    """兩塊板都要真的離開過 READY、daemon 行程要真的換過，否則 FAIL。"""
    bench = fu.FakeBench(tmp_path / "bench").install(monkeypatch)
    if arrange == "restart_noop":
        bench.restart_effective = False
    if arrange == "sticky":
        bench.sticky_ready.add("COM1")
    result = p1_hotplug.p1_hp_reorder(bench.ctx(bench.cfg(stage3=False)))
    if code is None:
        assert result.verdict == "PASS", result
    else:
        assert (result.verdict, result.reason_code) == ("FAIL", code), result


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("fields, code", [
    ({"reboot_proven": False}, "reboot_unproven"),
    ({"reboot_proven": False, "test_in_flight": False}, "reboot_unproven"),
    ({"reboot_proven": False, "test_incomplete": True}, "reboot_unproven"),
    ({"reboot_proven": False, "test_wal_stale": 1}, "stale_replayed_after_reboot"),
])
def test_f5_unproven_reboot_is_a_failure(fields, code):
    """沒有證明重開過就不能說「重開後沒有回放」：由 SKIP 改為 FAIL；已看到回放的仍是原本的 FAIL。"""
    result = f5.evaluate_stale_replay(SimpleNamespace(test_capture="# ", control_capture="STALE", **fields))
    assert (result.verdict, result.reason_code) == ("FAIL", code), result
