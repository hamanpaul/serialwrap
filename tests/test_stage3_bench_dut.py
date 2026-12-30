"""T6-2 L2／L3 接線 PR F：``bench-dut`` 的重開證明與指紋（情況表 F-1～F-3；F-4 在 ``test_stage3_dut_state.py``）。"""

from __future__ import annotations

import json

import pytest

from fakes_bench_dut import Boards
from tools.stage3 import __main__ as cli
from tools.stage3 import bench_dut

ENDPOINT = "/tmp/sw-bench-dut/side.sock"
pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


def _main(rig: Boards, action: str = "reset", *, budget: str = "400", **extra: str) -> int:
    return bench_dut.main(action, cli=rig.cli, endpoint=rig.endpoint, boards=list(rig.behavior), run=rig,
                          clock=rig.clock.now, sleep=rig.clock.sleep, env={"SW_STAGE3_DUT_BUDGET_S": budget} | extra)


@pytest.mark.parametrize("kind", ["ok", "noise", "uptime"])
def test_reset_reboots_each_board_once_and_proves_it(tmp_path, kind, capsys):
    rig = Boards(tmp_path, {"COM0": "ok", "COM1": kind}, ENDPOINT)
    assert _main(rig) == 0
    assert sorted(com for com, _ in rig.reboots) == ["COM0", "COM1"]
    assert rig.elapsed() >= rig.boot_s
    assert capsys.readouterr().err == ""


@pytest.mark.parametrize(("kind", "reboots", "reason"), [
    ("not_ready", [], "COM1: no baseline before reboot"),
    ("mute", [], "COM1: no baseline before reboot"),
    ("reject", ["COM0"], "COM1: reboot submission failed (SESSION_NOT_READY); it may still have been delivered"),
    ("lost_reply", ["COM0", "COM1"], "COM1: reboot submission failed (no reply); it may still have been delivered"),
    ("same", ["COM0", "COM1"], "COM1: boot_id does not prove a reboot"),
])
def test_reset_command_failures_name_the_board(tmp_path, kind, reboots, reason, capsys):
    """讀不到基準時一塊都不重開；其他失敗也不重送 reboot。"""
    rig = Boards(tmp_path, {"COM0": "ok", "COM1": kind}, ENDPOINT)
    assert _main(rig) == 1
    assert [com for com, _ in rig.reboots] == reboots
    err = capsys.readouterr().err
    assert reason in err and "COM0" not in err
    assert rig.elapsed() <= 400


def test_reset_stops_inside_the_budget(tmp_path, capsys):
    """預算用完前自己結束並指出沒完成的板子；每個呼叫的逾時不超過剩餘時間。"""
    rig = Boards(tmp_path, {"COM0": "ok", "COM1": "ok"}, ENDPOINT, boot_s=1000)
    assert _main(rig, budget="100") == 1
    assert rig.elapsed() <= 100
    err = capsys.readouterr().err
    assert "COM0: no reading after reboot" in err and "COM1: no reading after reboot" in err
    assert all(timeout <= 100 for _, timeout in rig.calls)


@pytest.mark.parametrize("budget", ["", "0", "2", "-5", "nan", "12.5", "x"])
def test_reset_without_a_usable_budget_runs_nothing(tmp_path, budget):
    rig = Boards(tmp_path, {"COM0": "ok"}, ENDPOINT)
    assert _main(rig, budget=budget) == 2
    assert rig.calls == []


@pytest.mark.parametrize("action", ["reset", "fingerprint"])
@pytest.mark.parametrize("endpoint", ["", "relative.sock", "tcp://127.0.0.1:48700", "/run/serialwrap/serialwrapd.sock",
                                      "/tmp/x/../serialwrap/serialwrapd.sock"])
def test_official_or_invalid_endpoint_runs_nothing(tmp_path, action, endpoint):
    """正式 daemon 的 socket 目錄與非正規路徑一律拒絕，一次呼叫都不發。"""
    rig = Boards(tmp_path, {"COM0": "ok"}, endpoint)
    assert _main(rig, action) == 2
    assert rig.calls == []


@pytest.mark.parametrize("action", ["reset", "fingerprint"])
def test_endpoint_must_be_the_verified_daemon(tmp_path, action):
    """A/B 核對過的 daemon 與命令列的端點不同，或端點是指向正式目錄的符號連結：一次呼叫都不發。"""
    rig = Boards(tmp_path, {"COM0": "ok"}, ENDPOINT)
    assert _main(rig, action, SW_STAGE3_DUT_ENDPOINT="/tmp/sw-bench-dut/other.sock") == 2
    assert rig.calls == []
    official = tmp_path / "serialwrap"
    official.mkdir()
    link = tmp_path / "side.sock"
    link.symlink_to(official / "serialwrapd.sock")
    linked = Boards(tmp_path, {"COM0": "ok"}, str(link))
    assert _main(linked, action) == 2
    assert linked.calls == []
    assert _main(rig, action, SW_STAGE3_DUT_ENDPOINT=ENDPOINT) == 0


def test_short_link_to_a_deep_directory_is_accepted(tmp_path):
    deep = tmp_path / ("d" * 60) / ("e" * 60)
    deep.mkdir(parents=True)
    link = tmp_path / "s"
    link.symlink_to(deep)
    rig = Boards(tmp_path, {"COM0": "ok"}, f"{link}/side.sock")
    assert len(str(deep)) > 107
    assert _main(rig, "fingerprint") == 0


@pytest.mark.parametrize("action", ["reset", "fingerprint"])
def test_alias_that_looks_like_another_com_does_not_redirect(tmp_path, action, capsys):
    """COM0 的 alias 叫 ``COM1`` 時，兩塊板仍各自收到自己的命令。"""
    rig = Boards(tmp_path, {"COM0": "ok", "COM1": "no_release"}, ENDPOINT, aliases={"COM0": "COM1"})
    assert _main(rig, action) == 0
    if action == "reset":
        assert [com for com, _ in rig.reboots] == ["COM0", "COM1"]
    else:
        document = json.loads(capsys.readouterr().out)
        assert "COM0.release" in document and "COM1.release" not in document


def test_unknown_board_reboots_nothing(tmp_path, capsys):
    rig = Boards(tmp_path, {"COM0": "ok"}, ENDPOINT)
    assert bench_dut.main("reset", cli=rig.cli, endpoint=ENDPOINT, boards=["COM0", "COM9"], run=rig,
                          clock=rig.clock.now, sleep=rig.clock.sleep, env={"SW_STAGE3_DUT_BUDGET_S": "400"}) == 1
    assert rig.reboots == [] and "distinct sessions" in capsys.readouterr().err


@pytest.mark.parametrize("boards", [[], ["COM0", "COM0"]])
def test_invalid_boards_run_nothing(tmp_path, boards):
    rig = Boards(tmp_path, {"COM0": "ok"}, ENDPOINT)
    assert bench_dut.main("reset", cli=rig.cli, endpoint=ENDPOINT, boards=boards, run=rig,
                          env={"SW_STAGE3_DUT_BUDGET_S": "400"}) == 2
    assert rig.calls == []


def test_fingerprint_respects_a_short_budget(tmp_path):
    """只剩 10 秒時，每個子程序的逾時與總時間都在 10 秒內。"""
    rig = Boards(tmp_path, {"COM0": "mute", "COM1": "mute"}, ENDPOINT, call_s=3)
    assert _main(rig, "fingerprint", budget="10") == 1
    at = 0.0
    for _, timeout in rig.calls:
        assert at + timeout <= 10
        at += 3


def test_fingerprint_output(tmp_path, capsys):
    rig = Boards(tmp_path, {"COM0": "noise", "COM1": "no_release"}, ENDPOINT)
    assert _main(rig, "fingerprint", budget="60") == 0
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 1
    assert json.loads(lines[0]) == {
        "COM0.kernel": "Linux version 6.6.1 (build@host) #1 SMP", "COM0.id": "prplOS", "COM0.release": "4.0",
        "COM1.kernel": "Linux version 6.6.1 (build@host) #1 SMP",
    }
    assert rig.reboots == []


def test_release_file_without_final_newline_is_read(tmp_path, capsys):
    rig = Boards(tmp_path, {"COM0": "no_newline"}, ENDPOINT)
    assert _main(rig, "fingerprint") == 0
    assert json.loads(capsys.readouterr().out)["COM0.release"] == "4.0"


@pytest.mark.parametrize("kind", ["mute", "bad_release"])
def test_fingerprint_failure_prints_no_document(tmp_path, kind, capsys):
    """讀不到，或發行檔存在但讀取失敗，都不輸出物件。"""
    rig = Boards(tmp_path, {"COM0": "ok", "COM1": kind}, ENDPOINT)
    assert _main(rig, "fingerprint", budget="60") == 1
    captured = capsys.readouterr()
    assert captured.out == "" and "COM1: fingerprint unreadable" in captured.err
    assert rig.elapsed() <= 60


@pytest.mark.parametrize("action", ["reset", "fingerprint"])
def test_uses_only_given_endpoint(tmp_path, action):
    """F-3：替身逐一斷言每個呼叫的開頭就是指定的 CLI 與 ``--endpoint``。"""
    rig = Boards(tmp_path, {"COM0": "ok"}, ENDPOINT)
    assert _main(rig, action) == 0
    assert rig.calls and all(argv[1:3] == ["--endpoint", ENDPOINT] for argv, _ in rig.calls)


def test_command_line_reaches_the_tool(monkeypatch):
    seen: list[tuple] = []
    monkeypatch.setattr(bench_dut, "main", lambda action, **kw: seen.append((action, kw)) or 1)
    assert cli.main(["bench-dut", "reset", "--cli", "/x/sw", "--endpoint", ENDPOINT,
                     "--board", "COM0", "--board", "COM1"]) == 1
    assert seen == [("reset", {"cli": "/x/sw", "endpoint": ENDPOINT, "boards": ["COM0", "COM1"]})]
    assert cli.main(["bench-dut", "reset", "--cli", "/x/sw", "--endpoint", ENDPOINT]) == 2
