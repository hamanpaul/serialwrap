"""#122 drivers 純函式單測（不碰 live）。"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from types import SimpleNamespace

import fakes_usbipd as fu
from realhw import drivers
import pytest

# 平台 marker 放在各函式（T6-2 L2／L3 接線 PR A2 在本檔加入 posix_only 節點；稽核禁止模組層與函式層混用）。
pytestmark = [pytest.mark.memory_only]

USBIPD_LIST = """Connected:
BUSID  VID:PID    DEVICE                        STATE
8-1    0403:6001  USB Serial Converter          Attached
8-2    0403:6001  USB Serial Converter          Attached

Persisted:
GUID  DEVICE
"""


@pytest.mark.core_portable
def test_parse_usbipd_list_maps_busids():
    got = drivers.parse_usbipd_list(USBIPD_LIST)
    assert got == ["8-1", "8-2"]


@pytest.mark.core_portable
def test_swcli_exe_injectable(monkeypatch):
    """#155：SwCli 可注入執行檔路徑（#154 pin 防線）；未注入時維持裸 PATH 行為。"""
    import subprocess

    captured: dict[str, list[str]] = {}

    def fake_run(argv, timeout=30.0):
        captured["argv"] = list(argv)
        return subprocess.CompletedProcess(argv, 0, stdout="{}", stderr="")

    monkeypatch.setattr(drivers, "_run", fake_run)
    drivers.SwCli(exe="/opt/bin/serialwrap").run("doctor")
    assert captured["argv"][0] == "/opt/bin/serialwrap"
    drivers.SwCli().run("doctor")
    assert captured["argv"][0] == "serialwrap"


@pytest.mark.core_portable
def test_strip_ansi():
    assert drivers.strip_ansi("a\x1b[31mred\x1b[0mb\x1b(B") == "aredb"


@pytest.mark.core_portable
def test_find_marker_ignores_ansi_and_wraps():
    pane = "prompt$ echo MARK_42\r\n\x1b[1mMARK_42\x1b[0m\r\nprompt$"
    assert drivers.find_marker(pane, "MARK_42")
    assert not drivers.find_marker(pane, "MARK_99")


WIN_SESSIONS = {
    "ok": True,
    "sessions": [
        {"com": "COM3", "state": "READY", "device_by_id": "USB\\VID_0403+PID_6001+AQ00OAQ7A"},
        {"com": "COM4", "state": "DETACHED", "device_by_id": ""},
        {"com": "COM5", "state": "ATTACHED", "device_by_id": ""},
        {"com": "COM6", "state": "RELEASED", "device_by_id": ""},
    ],
}


@pytest.mark.core_portable
def test_parse_win_held_excludes_detached_and_released():
    held = drivers.parse_win_held(WIN_SESSIONS)
    assert [h["com"] for h in held] == ["COM3", "COM5"]
    assert held[0]["state"] == "READY"


@pytest.mark.core_portable
def test_match_held_for_serial_exact_hit():
    held = drivers.parse_win_held(WIN_SESSIONS)
    hit = drivers.match_held_for_serial(held, "AQ00OAQ7")
    assert hit is not None and hit["com"] == "COM3"


@pytest.mark.core_portable
def test_match_held_for_serial_fallback_and_miss():
    held = [{"com": "COM7", "state": "ATTACHED", "device_by_id": ""}]
    assert drivers.match_held_for_serial(held, "AC01QZT0") == held[0]
    held2 = [{"com": "COM8", "state": "READY", "device_by_id": "OTHER_SERIAL"}]
    assert drivers.match_held_for_serial(held2, "AC01QZT0") is None
    assert drivers.match_held_for_serial([], "AC01QZT0") is None


@pytest.mark.core_portable
def test_plan_hp_rescue_release_then_retry_when_held():
    assert drivers.plan_hp_rescue(True, "COM3", 0) == ("win_release:COM3", "attach_retry")
    assert drivers.plan_hp_rescue(True, "COM3", 1) == ("win_release:COM3", "attach_retry")


@pytest.mark.core_portable
def test_plan_hp_rescue_bare_retry_when_not_held_or_no_win():
    assert drivers.plan_hp_rescue(False, None, 0) == ("attach_retry",)
    assert drivers.plan_hp_rescue(True, None, 0) == ("attach_retry",)


@pytest.mark.core_portable
def test_plan_hp_rescue_exhausted_is_fail_attended():
    assert drivers.plan_hp_rescue(True, "COM3", 2) == ("fail_attended",)
    assert drivers.plan_hp_rescue(False, None, 2) == ("fail_attended",)
    assert drivers.plan_hp_rescue(True, None, 5) == ("fail_attended",)


@pytest.mark.core_portable
def test_usbipd_attach_returns_rc(monkeypatch):
    monkeypatch.setattr(drivers, "_run",
                        lambda argv, timeout=30.0: SimpleNamespace(returncode=17, stdout="", stderr=""))
    assert drivers.Usbipd("/x").attach("8-1") == 17


@pytest.mark.core_portable
def test_classify_topology_run_pass_and_skip():
    assert drivers.classify_topology_run(0, "[serialwrap] === 拓樸 1／direct：PASS ===") == \
        ("PASS", "", "", "")
    v, cat, code, _ = drivers.classify_topology_run(
        0, "[serialwrap] SKIP：docker daemon 不可連（docker info 失敗）…")
    assert (v, cat, code) == ("SKIP", "environment", "docker_unavailable")


@pytest.mark.core_portable
def test_classify_topology_run_environment_signals():
    v, cat, code, reason = drivers.classify_topology_run(1, "[serialwrap] FAIL: docker build 失敗")
    assert (v, cat, code) == ("FAIL", "environment", "docker_build_failed")
    assert "docker build" in reason
    v, cat, code, _ = drivers.classify_topology_run(
        1, "[serialwrap] FAIL: sw-rt-uart1-9：uart harness（fake target + serialwrapd）逾時未就緒")
    assert (v, cat, code) == ("FAIL", "environment", "harness_not_ready")


@pytest.mark.core_portable
def test_classify_topology_run_assertion_failure_is_test():
    tail = "[serialwrap] FAIL: assertion⑤：sw-rt-agent1 port 7777 bind 位址非 loopback：0.0.0.0:7777"
    v, cat, code, reason = drivers.classify_topology_run(1, tail)
    assert (v, cat, code) == ("FAIL", "test", "tunnel_assertion_failed")
    assert "assertion⑤" in reason
    v, cat, code, reason = drivers.classify_topology_run(124, "…被截斷的輸出…")
    assert (v, cat, code) == ("FAIL", "test", "tunnel_assertion_failed")
    assert "rc=124" in reason


@pytest.mark.core_portable
def test_classify_topology_run_python_timeout_is_environment():
    v, cat, code, reason = drivers.classify_topology_run(-1, "…（逾時 1800s 遭終止）")
    assert (v, cat, code) == ("FAIL", "environment", "harness_timeout")
    assert "逾時" in reason


@pytest.mark.core_portable
def test_remote_state_dir_resolution_order(tmp_path):
    assert drivers.remote_state_dir({"SERIALWRAP_RUN_DIR": str(tmp_path)}) == tmp_path / "remote"
    assert drivers.remote_state_dir({"SERIALWRAP_STATE_DIR": str(tmp_path)}) == tmp_path / "remote"
    assert drivers.remote_state_dir({"XDG_RUNTIME_DIR": str(tmp_path)}) == \
        tmp_path / "serialwrap" / "remote"
    got = drivers.remote_state_dir({})
    # 以 Path.parts 比對尾段，避免字串後綴依賴 "/"（Windows 分隔符為反斜線）
    assert Path(got).parts[-5:] == (".local", "state", "serialwrap", "run", "remote")


@pytest.mark.core_portable
def test_submit_and_wait_forwards_source(monkeypatch):
    """P2-T14：SwCli.submit_and_wait(..., source=) 以 --source 帶入提交來源（lr-mixed 每 worker 一個 source）。

    未指定 source 時 argv 不得出現 --source（維持既有行為）。
    """
    import subprocess

    argvs: list[list[str]] = []

    def fake_run(argv, timeout=30.0):
        argvs.append(list(argv))
        out = '{"cmd_id":"c1"}' if "submit" in argv else '{"command":{"status":"done"}}'
        return subprocess.CompletedProcess(argv, 0, stdout=out, stderr="")

    monkeypatch.setattr(drivers, "_run", fake_run)

    drivers.SwCli().submit_and_wait("COM0", "echo x", settle_s=0, poll_s=0, source="agent:rhw2")
    submit = next(a for a in argvs if "submit" in a)
    assert "--source" in submit
    assert submit[submit.index("--source") + 1] == "agent:rhw2"

    argvs.clear()
    drivers.SwCli().submit_and_wait("COM0", "echo x", settle_s=0, poll_s=0)
    submit = next(a for a in argvs if "submit" in a)
    assert "--source" not in submit


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A2：USB 身分核對


def _usb_boards(by_id: Path) -> list[dict]:
    """兩塊板（``fu.BOARDS``），宣告的 by-id 路徑是暫存目錄裡指向 ``/dev/null``（字元裝置）的連結。"""
    boards = []
    for board in fu.BOARDS:
        link = by_id / fu.by_id_name(board["serial"])
        if not os.path.lexists(link):
            os.symlink(os.devnull, link)
        boards.append({**board, "device_by_id": str(link)})
    return boards


def _usb_devices() -> list[dict]:
    """與 ``fu.BOARDS`` 相符的 ``Devices``：兩塊板、一個無關裝置、一筆未連接的 persisted 裝置。
    COM1 的 serial 故意用小寫（UB-1 第 2 點不分大小寫）。欄位格式為推論，見 ``fakes_usbipd``。"""
    return [fu.device_entry("8-1", "AC01QZT0"), fu.device_entry("8-2", "aq00oaq7"),
            fu.device_entry("9-1", fu.OTHER_SERIAL), fu.device_entry(None, "SWPERSIST")]


def _usb_state(devices: list[dict]) -> str:
    return json.dumps({"Devices": devices})


@pytest.mark.posix_only
@pytest.mark.parametrize("variant", ["ok", "busid_is_other_device", "serial_twice", "busid_absent", "not_json",
                                     "field_missing", "link_missing", "link_other_serial"])
def test_usb_identity(tmp_path, monkeypatch, variant):
    """A-9（UB-1，T6-2 L2／L3 接線設計 §2.9、§3.1）：``drivers.usb_identity_confirmed`` 是純函式，只有
    「BUSID 恰一個、``InstanceId`` 最後一段是該板 serial、serial 不重複、宣告的 by-id 連結成立」才回 True。
    每個反例只從成立的資料改一處，並先確認未改動時成立。``require_link=False`` 是 attach 前的核對（板子不在
    Linux 這側，不要求連結）。"""
    def refuse(*args, **kwargs):
        raise AssertionError("純函式不得啟動子程序")

    monkeypatch.setattr(drivers, "_run", refuse)
    for name in ("run", "Popen", "call", "check_call", "check_output"):
        monkeypatch.setattr(subprocess, name, refuse)
    by_id = tmp_path / "by-id"
    by_id.mkdir()
    boards = _usb_boards(by_id)
    devices = _usb_devices()
    base = _usb_state(devices)

    def check(state=base, checked=None, *, require_link=True):
        return drivers.usb_identity_confirmed(state, by_id, boards if checked is None else checked,
                                              require_link=require_link)

    def edit(index, **values):
        """回傳改掉第 ``index`` 筆裝置後的 JSON；值為 ``...`` 表示刪掉該鍵。"""
        changed = [dict(item) for item in devices]
        for key, value in values.items():
            if value is ...:
                del changed[index][key]
            else:
                changed[index][key] = value
        return _usb_state(changed)

    control = {"both": check(), "each": [check(checked=[board]) for board in boards],
               "attach": check(require_link=False)}
    assert control == {"both": True, "each": [True, True], "attach": True}

    if variant == "ok":
        return
    observed: dict[str, object] = {}
    if variant == "busid_is_other_device":
        taken = edit(1, InstanceId=fu.instance_id(fu.OTHER_SERIAL + "2"))
        moved = _usb_state([*[dict(item) for item in devices if item["BusId"] != "8-2"],
                            fu.device_entry("8-2", fu.OTHER_SERIAL + "2"), fu.device_entry("8-7", "AQ00OAQ7")])
        shared = _usb_state([*devices, fu.device_entry("8-2", fu.OTHER_SERIAL + "3")])  # 同一 BUSID 兩個裝置
        observed = {"taken": check(taken), "taken_first_still_ok": check(taken, [boards[0]]),
                    "board_moved": check(moved), "shared_busid": check(shared),
                    "taken_before_attach": check(taken, [boards[1]], require_link=False)}
        expected = {"taken": False, "taken_first_still_ok": True, "board_moved": False, "shared_busid": False,
                    "taken_before_attach": False}
    elif variant == "serial_twice":
        for label, serial in (("same_case", "AQ00OAQ7"), ("other_case", "Aq00oaQ7")):
            state = _usb_state([*devices, fu.device_entry("9-2", serial)])
            observed[label] = check(state)
            observed[label + "_before_attach"] = check(state, [boards[1]], require_link=False)
        expected = dict.fromkeys(observed, False)
    elif variant == "busid_absent":
        gone = _usb_state([item for item in devices if item["BusId"] != "8-2"])
        observed = {"gone": check(gone), "moved": check(edit(1, BusId="8-7")), "unplugged": check(edit(1, BusId=None)),
                    "gone_before_attach": check(gone, [boards[1]], require_link=False)}
        expected = dict.fromkeys(observed, False)
    elif variant == "not_json":
        for label, state in (("empty", ""), ("text", "usbipd: error: unknown command"), ("truncated", base[:-2])):
            observed[label] = check(state)
        expected = dict.fromkeys(observed, False)
    elif variant == "field_missing":
        states = {"no_instance_id": edit(1, InstanceId=...), "null_instance_id": edit(1, InstanceId=None),
                  "no_bus_id": edit(1, BusId=...), "empty_object": "{}", "null_devices": '{"Devices": null}',
                  "top_level_list": json.dumps(devices)}
        observed = {label: check(state) for label, state in states.items()}
        for key in ("busid", "serial", "device_by_id"):
            observed["board_without_" + key] = check(
                checked=[{name: value for name, value in boards[1].items() if name != key}])
        expected = dict.fromkeys(observed, False)
    elif variant == "link_missing":
        link = Path(boards[1]["device_by_id"])
        regular = tmp_path / "regular-file"
        regular.write_text("", encoding="utf-8")
        for label, target in (("absent", None), ("dangling", tmp_path / "sw-absent"), ("regular_file", regular)):
            link.unlink()
            if target is not None:
                os.symlink(target, link)
            observed[label] = check()
            if target is None:
                observed["absent_first_board_ok"] = check(checked=[boards[0]])
                observed["absent_before_attach"] = check(require_link=False)
                os.symlink(os.devnull, link)
        expected = {"absent": False, "absent_first_board_ok": True, "absent_before_attach": True,
                    "dangling": False, "regular_file": False}
    else:
        names = {"other_board": fu.by_id_name("AC01QZT0") + "-copy", "longer_serial": fu.by_id_name("AQ00OAQ7A"),
                 "prefixed_serial": fu.by_id_name("XAQ00OAQ7")}
        for label, name in names.items():
            link = by_id / name
            os.symlink(os.devnull, link)
            observed[label] = check(checked=[{**boards[1], "device_by_id": str(link)}])
        expected = dict.fromkeys(observed, False)
    assert observed == expected
