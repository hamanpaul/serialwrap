"""realhw case 薄層單測（monkeypatch，不碰 docker/真板）。"""
from __future__ import annotations

import os
import subprocess
from pathlib import Path
from types import SimpleNamespace

import fakes_usbipd as fu
from realhw import harness
from realhw.cases import p1_hotplug
import pytest

# 平台 marker 放在各函式（T6-2 L2／L3 接線 PR A2 在本檔加入 posix_only 節點；稽核禁止模組層與函式層混用）。
pytestmark = [pytest.mark.memory_only]


class _Ctx:
    def __init__(self, tmp_path):
        self.cfg = {"boards": [{"com": "COM1", "serial": "AQ00OAQ7", "busid": "8-2"}]}
        self.report_dir = tmp_path
        self.case_dir = tmp_path
        self.sw = None
        self.tmux = None
        self.systemd = None
        self.usbipd = None
        self.win = None

    def note(self, name: str, content: str) -> str:
        p = self.case_dir / name
        p.write_text(content, encoding="utf-8")
        return p.name


@pytest.mark.core_portable
def test_attach_with_rescue_releases_windows_holder_then_succeeds(tmp_path):
    ctx = _Ctx(tmp_path)
    calls = []

    class _Usbipd:
        def __init__(self):
            self.rcs = [1, 0]

        def attach(self, busid):
            calls.append(("attach", busid))
            return self.rcs.pop(0)

    class _Win:
        def available(self):
            return True

        def held_devices(self):
            calls.append(("held",))
            return [{"com": "COM3", "state": "READY", "device_by_id": "AQ00OAQ7"}]

        def release(self, com):
            calls.append(("release", com))
            return {"ok": True, "_rc": 0}

    ctx.usbipd = _Usbipd()
    ctx.win = _Win()
    ok, code = p1_hotplug._attach_with_rescue(ctx, ctx.cfg["boards"][0], [])
    assert (ok, code) == (True, "")
    assert ("release", "COM3") in calls


@pytest.mark.core_portable
def test_attach_with_rescue_exhaustion_reports_windows_holder_reason(tmp_path):
    ctx = _Ctx(tmp_path)

    class _Usbipd:
        def attach(self, busid):
            return 1

    class _Win:
        def available(self):
            return True

        def held_devices(self):
            return [{"com": "COM3", "state": "READY", "device_by_id": "AQ00OAQ7"}]

        def release(self, com):
            return {"ok": True, "_rc": 0}

    ctx.usbipd = _Usbipd()
    ctx.win = _Win()
    ok, code = p1_hotplug._attach_with_rescue(ctx, ctx.cfg["boards"][0], [])
    assert (ok, code) == (False, "windows_daemon_holds_device")


@pytest.mark.core_portable
def test_remote_cases_register_and_rm_live_e2e_is_monkeypatchable(tmp_path, monkeypatch):
    from realhw.cases import remote

    ids = {c.id for c in harness.REGISTRY if c.tier == "remote"}
    assert {"rm-topo-direct", "rm-topo-nat-host", "rm-topo-dual-nat", "rm-topo-gwports",
            "rm-live-e2e", "rm-live-orphan", "rm-live-cycle"} <= ids

    monkeypatch.setattr(remote, "_ensure_image", lambda ctx: "docker build 失敗 rc=1")
    ctx = _Ctx(tmp_path)
    ctx.sw = SimpleNamespace(run=lambda *args, **kwargs: {})
    result = remote.rm_live_e2e(ctx)
    assert result.verdict == "FAIL"
    assert result.category == "environment"
    assert result.reason_code == "docker_build_failed"


@pytest.mark.core_portable
def test_start_ssh_peer_exports_key_without_absolute_home_literal(tmp_path, monkeypatch):
    from realhw.cases import remote

    ctx = _Ctx(tmp_path)
    calls = []

    def fake_run(argv, capture_output=True, text=True, timeout=None, env=None):
        calls.append(tuple(str(x) for x in argv))
        if argv[:3] == ["docker", "rm", "-f"]:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[:5] == ["docker", "run", "-d", "--init", "--name"]:
            return SimpleNamespace(returncode=0, stdout="cid\n", stderr="")
        if argv[:4] == ["docker", "exec", argv[2], "bash"]:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[:3] == ["docker", "exec", argv[2]] and argv[3:] == ["pgrep", "-x", "sshd"]:
            return SimpleNamespace(returncode=0, stdout="123\n", stderr="")
        if argv[:3] == ["docker", "inspect", "-f"]:
            return SimpleNamespace(returncode=0, stdout="172.18.0.3\n", stderr="")
        if argv[:4] == ["docker", "exec", "-u", "tester"] and argv[5:7] == ["bash", "-lc"]:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[:2] == ["docker", "cp"]:
            Path(argv[-1]).write_text("KEY", encoding="utf-8")
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[:4] == ["docker", "exec", "-u", "tester"] and argv[5:7] == ["rm", "-f"]:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        raise AssertionError(f"unexpected argv: {argv}")

    monkeypatch.setattr(remote.subprocess, "run", fake_run)

    name, ip, key = remote._start_ssh_peer(ctx, "unit")

    assert name.startswith("rhwlive-unit-")
    assert ip == "172.18.0.3"
    assert key == tmp_path / "id_ed25519"
    assert key.read_text(encoding="utf-8") == "KEY"
    banned = "/" + "home" + "/tester/"
    assert all(banned not in " ".join(cmd) for cmd in calls)


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A1：remote 案的資源標記


_PID = 123
_TAG = "0123456789abcdef"
_OTHER_TAG = "fedcba9876543210"
# 別人的資源：同 pid 沒有標記、pid 相近（rhw1234 含子字串 rhw123）、同 pid 但別的標記。
_OTHER_CONTAINERS = ("sw-rt-uart1-rhw123", "sw-rt-uart1-rhw1234", "sw-rt-agent1-rhw1234",
                     f"sw-rt-uart1-rhw123-{_OTHER_TAG}", "rhwlive-e2e-1234")
_OTHER_NETWORKS = ("net_direct_rhw123", "net_direct_rhw1234", f"net_direct_rhw123-{_OTHER_TAG}")


class _FakeDocker:
    """``subprocess.run`` 的替身：模擬隧道腳本與 ``docker`` 命令。``--filter name=`` 與 docker 相同，是子字串比對；
    資源的 id 就是名稱。腳本建立的資源名稱照 ``remote_tunnel_test.sh``，由傳入的 ``SUFFIX`` 決定。"""

    def __init__(self) -> None:
        self.containers = list(_OTHER_CONTAINERS)
        self.networks = list(_OTHER_NETWORKS)
        self.created: list[str] = []
        self.removed: list[str] = []
        self.calls: list[list[str]] = []
        self.suffix: str | None = None

    def __call__(self, argv, *args, **kwargs):
        argv = [str(token) for token in argv]
        self.calls.append(argv)
        return SimpleNamespace(returncode=0, stdout=self._answer(argv, kwargs), stderr="")

    def _create(self, store: list[str], name: str) -> None:
        store.append(name)
        self.created.append(name)

    def _remove(self, store: list[str], names: list[str]) -> None:
        for name in names:
            if name in store:
                store.remove(name)
                self.removed.append(name)

    def _answer(self, argv: list[str], kwargs: dict) -> str:
        if argv[0] == "bash":
            self.suffix = kwargs["env"]["SUFFIX"]
            self._create(self.containers, f"sw-rt-uart1-{self.suffix}")
            self._create(self.containers, f"sw-rt-agent1-{self.suffix}")
            self._create(self.networks, f"net_direct_{self.suffix}")
            return "OK\n"
        for head, store in ((["docker", "ps", "-aq"], self.containers), (["docker", "network", "ls", "-q"], self.networks)):
            if argv[:len(head)] == head:
                assert argv[len(head):-1] == ["--filter"] and argv[-1].startswith("name="), argv
                needle = argv[-1].removeprefix("name=")
                return "".join(f"{name}\n" for name in store if needle in name)
        if argv[:3] == ["docker", "rm", "-f"]:
            self._remove(self.containers, argv[3:])
            return ""
        if argv[:3] == ["docker", "network", "rm"]:
            self._remove(self.networks, argv[3:])
            return ""
        if argv[:5] == ["docker", "run", "-d", "--init", "--name"]:
            self._create(self.containers, argv[5])
            return "cid\n"
        if argv[:2] == ["docker", "inspect"]:
            return "172.18.0.3\n"
        if argv[:2] == ["docker", "cp"]:
            Path(argv[-1]).write_text("KEY", encoding="utf-8")
            return ""
        if argv[:2] == ["docker", "exec"]:
            return ""
        raise AssertionError(f"unexpected argv: {argv}")


def _refuse_process(*args, **kwargs):
    raise AssertionError(f"測試不得啟動真實子程序：{args[:1]!r}")


@pytest.mark.core_portable
@pytest.mark.parametrize("variant", ["side", "standalone"])
def test_remote_resources_use_tag(tmp_path, monkeypatch, variant):
    """A-6（RS-2，T6-2 L2／L3 接線設計 §2.10、§3.1）：有 ``SW_STAGE3_RESOURCE_TAG`` 時，remote 案的容器與網路
    名稱帶標記、清掃只用標記比對、只刪帶標記的；沒有時 docker 呼叫與名稱和現在相同。"""
    from realhw.cases import remote

    side = variant == "side"
    if side:
        monkeypatch.setenv("SW_STAGE3_RESOURCE_TAG", _TAG)
    else:
        monkeypatch.delenv("SW_STAGE3_RESOURCE_TAG", raising=False)
    monkeypatch.setattr(os, "getpid", lambda: _PID)
    docker = _FakeDocker()
    monkeypatch.setattr(remote.subprocess, "run", docker)
    for name in ("Popen", "call", "check_call", "check_output"):
        monkeypatch.setattr(subprocess, name, _refuse_process)
    ctx = _Ctx(tmp_path)

    result = remote._run_topology(ctx, "direct")
    topology_calls = list(docker.calls)
    topology_created = list(docker.created)
    topology_removed = list(docker.removed)
    others_left = [name for name in (*_OTHER_CONTAINERS, *_OTHER_NETWORKS)
                   if name in docker.containers or name in docker.networks]
    docker.calls.clear()
    docker.created.clear()
    peer, ip, key = remote._start_ssh_peer(ctx, "e2e")
    peer_calls = list(docker.calls)

    assert result.verdict == "PASS"
    assert (ip, key) == ("172.18.0.3", tmp_path / "id_ed25519")
    assert len(topology_created) == 3
    if side:
        filters = [argv[-1] for argv in topology_calls if "--filter" in argv]
        observed = {
            "created_tagged": [_TAG in name for name in topology_created],
            "filters": filters,
            "removed": sorted(topology_removed),
            "others_left": others_left,
            "peer_tagged": (peer.startswith("rhwlive-e2e-"), _TAG in peer, docker.created == [peer]),
        }
        assert observed == {
            "created_tagged": [True, True, True],
            "filters": [f"name={_TAG}", f"name={_TAG}"],
            "removed": sorted(topology_created),
            "others_left": [*_OTHER_CONTAINERS, *_OTHER_NETWORKS],
            "peer_tagged": (True, True, True),
        }, topology_calls
        return

    # standalone：呼叫序列、``SUFFIX`` 與名稱逐項等於現行行為（含現行的子字串比對）。
    suffix = f"rhw{_PID}"
    assert docker.suffix == suffix
    swept_containers = [name for name in (*_OTHER_CONTAINERS, f"sw-rt-uart1-{suffix}", f"sw-rt-agent1-{suffix}")
                        if suffix in name]
    swept_networks = [name for name in (*_OTHER_NETWORKS, f"net_direct_{suffix}") if suffix in name]
    assert topology_calls == [
        ["bash", str(remote._SCRIPT), "direct"],
        ["docker", "ps", "-aq", "--filter", f"name={suffix}"],
        ["docker", "rm", "-f", *swept_containers],
        ["docker", "network", "ls", "-q", "--filter", f"name={suffix}"],
        ["docker", "network", "rm", *swept_networks],
    ]
    assert peer == f"rhwlive-e2e-{_PID}"
    temp_key = f"/tmp/{peer}-id_ed25519"
    assert peer_calls == [
        ["docker", "rm", "-f", peer],
        ["docker", "run", "-d", "--init", "--name", peer, remote._IMAGE_TAG, "sleep", "infinity"],
        ["docker", "exec", peer, "bash", "-c", "mkdir -p /run/sshd && /usr/sbin/sshd"],
        ["docker", "exec", peer, "pgrep", "-x", "sshd"],
        ["docker", "inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", peer],
        ["docker", "exec", "-u", "tester", peer, "bash", "-lc", f"install -m 600 ~/.ssh/id_ed25519 {temp_key}"],
        ["docker", "cp", f"{peer}:{temp_key}", str(tmp_path / "id_ed25519")],
        ["docker", "exec", "-u", "tester", peer, "rm", "-f", temp_key],
    ]


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A2：熱插拔的 USB 身分核對


_UNCONFIRMED = ("FAIL", "usb_identity_unconfirmed", "environment")
_HOTPLUG = {"cycle": p1_hotplug.p1_hp_cycle, "reorder": p1_hotplug.p1_hp_reorder}


def _hotplug(tmp_path, monkeypatch, name, case, *, stage3=True, arrange=None):
    """在新的假 bench 上跑一次熱插拔案例；``arrange(bench)`` 安排情境。回傳 (bench, 案例結果)。"""
    with monkeypatch.context() as patch:
        bench = fu.FakeBench(tmp_path / name).install(patch)
        if arrange is not None:
            arrange(bench)
        result = _HOTPLUG[case](bench.ctx(bench.cfg(stage3=stage3)))
    return bench, result


def _outcome(result):
    return (result.verdict, result.reason_code, result.category)


@pytest.mark.posix_only
@pytest.mark.parametrize("case", ["cycle", "reorder"])
def test_hotplug_confirms_all_boards_first(tmp_path, monkeypatch, case):
    """A-10（UB-2，T6-2 L2／L3 接線設計 §2.9、§3.1）：第二塊板的 BUSID 被別的裝置占用時，第一次 detach 之前就
    判 FAIL ``usb_identity_unconfirmed``，detach 0 次。

    「第二塊」取只核對自己要動的板子時抓不到的那一塊：``cycle`` 只動 COM1，壞的是 COM0；``reorder`` 先拔 COM0，
    壞的是 COM1。``confirmed`` 是對照（身分都對時照常進行）；``state_failed`` 是 ``usbipd state`` 失敗（stdout 仍是
    完整 JSON），UB-1 規定命令失敗算不成立。"""
    bystander = {"cycle": "8-1", "reorder": "8-2"}[case]

    def state_failed(bench):
        bench.state_rc = 1

    scenarios = {"confirmed": None, "second_board_taken": lambda bench: bench.swap(bystander),
                 "state_failed": state_failed}
    observed = {}
    for name, arrange in scenarios.items():
        bench, result = _hotplug(tmp_path, monkeypatch, name, case, arrange=arrange)
        observed[name] = {"outcome": _outcome(result), "detach": bench.of("detach"), "attach": bench.of("attach"),
                          "unguarded": bench.unguarded()}

    moved = {"cycle": (["8-2"], ["8-2"]), "reorder": (["8-1", "8-2"], ["8-2", "8-1"])}[case]
    refused = {"outcome": _UNCONFIRMED, "detach": [], "attach": [], "unguarded": []}
    assert observed == {
        "confirmed": {"outcome": ("PASS", "", ""), "detach": moved[0], "attach": moved[1], "unguarded": []},
        "second_board_taken": refused,
        "state_failed": refused,
    }


@pytest.mark.posix_only
@pytest.mark.parametrize("phase", ["attach", "retry", "restore", "standalone"])
def test_hotplug_rechecks_before_each_action(tmp_path, monkeypatch, phase):
    """A-11（UB-3，T6-2 L2／L3 接線設計 §2.9、§3.1）：detach 之後 BUSID 換成別的裝置時，不對它 attach，判 FAIL；
    重試與 ``_ensure_attached`` 的還原也一樣。Stage 3 的每個 detach／attach 前一個事件必須是 ``usbipd state``。
    ``standalone``（設定沒有 ``endpoint``）的命令與等待序列和現在相同。"""
    observed = {}

    def record(name, bench, result, *, count=None, outcome=True):
        item = {"attach": bench.of("attach"), "unguarded": bench.unguarded()}
        if count is not None:
            item["attach"] = bench.of("attach").count(count)
        item["outcome"] = _outcome(result) if outcome else result.verdict
        observed[name] = item

    if phase == "attach":
        swapped = lambda bench: bench.once(("detach", "8-2"), lambda: bench.swap("8-2"))  # noqa: E731
        record("cycle", *_hotplug(tmp_path, monkeypatch, "cycle", "cycle", arrange=swapped))
        # reorder 在兩次 detach 之後換掉先回插的 8-2。
        record("reorder_first", *_hotplug(tmp_path, monkeypatch, "first", "reorder", arrange=swapped), count="8-2")
        # 8-2 回插當下換掉 8-1：只在兩次 attach 之前核對一次的實作抓不到。
        between = lambda bench: bench.once(("attach", "8-2"), lambda: bench.swap("8-1"))  # noqa: E731
        record("reorder_second", *_hotplug(tmp_path, monkeypatch, "second", "reorder", arrange=between), count="8-1")
        expected = {
            "cycle": {"attach": [], "unguarded": [], "outcome": _UNCONFIRMED},
            "reorder_first": {"attach": 0, "unguarded": [], "outcome": _UNCONFIRMED},
            "reorder_second": {"attach": 0, "unguarded": [], "outcome": _UNCONFIRMED},
        }
    elif phase == "retry":
        def same_device(bench):
            bench.attach_rcs = [1]

        def other_device(bench):
            bench.attach_rcs = [1]
            bench.once(("attach", "8-2"), lambda: bench.swap("8-2"))

        record("same_device", *_hotplug(tmp_path, monkeypatch, "same", "cycle", arrange=same_device))
        record("other_device", *_hotplug(tmp_path, monkeypatch, "other", "cycle", arrange=other_device))
        expected = {
            "same_device": {"attach": ["8-2", "8-2"], "unguarded": [], "outcome": ("PASS", "", "")},
            "other_device": {"attach": ["8-2"], "unguarded": [], "outcome": _UNCONFIRMED},
        }
    elif phase == "restore":
        # ``_ensure_attached`` 只補 ``usbipd list`` 看不到的 busid，所以情境要讓收尾那次 list 看不到它。
        # 案例本來會 PASS：回插成功之後換裝置，收尾想 attach 時必須拒絕並改判 FAIL。
        def cycle_after_attach(bench):
            bench.once(("attach", "8-2"), lambda: bench.hide_and_swap("8-2"))

        def reorder_after_restart(bench):
            bench.once(("restart",), lambda: bench.hide_and_swap("8-1"))

        # 案例已經 FAIL（detach 沒被偵測到）：收尾仍不得 attach，判定維持 FAIL（reason_code 見 SPEC-GAPS）。
        def already_failed(bench):
            bench.sticky_ready.add("COM1")
            bench.once(("detach", "8-2"), lambda: bench.hide_and_swap("8-2"))

        record("cycle", *_hotplug(tmp_path, monkeypatch, "cycle", "cycle", arrange=cycle_after_attach))
        record("reorder", *_hotplug(tmp_path, monkeypatch, "reorder", "reorder", arrange=reorder_after_restart),
               count="8-1")
        record("already_failed", *_hotplug(tmp_path, monkeypatch, "failed", "cycle", arrange=already_failed),
               outcome=False)
        expected = {
            "cycle": {"attach": ["8-2"], "unguarded": [], "outcome": _UNCONFIRMED},
            "reorder": {"attach": 1, "unguarded": [], "outcome": _UNCONFIRMED},
            "already_failed": {"attach": [], "unguarded": [], "outcome": "FAIL"},
        }
    else:
        def cycle_retry(bench):
            bench.attach_rcs = [1]
            bench.once(("detach", "8-2"), lambda: bench.swap("8-2"))

        def cycle_restore(bench):
            bench.once(("attach", "8-2"), lambda: bench.hide_and_swap("8-2"))

        def reorder_swapped(bench):
            bench.once(("detach", "8-2"), lambda: bench.swap("8-2"))

        for name, case, arrange in (("cycle_retry", "cycle", cycle_retry),
                                    ("cycle_restore", "cycle", cycle_restore),
                                    ("reorder", "reorder", reorder_swapped)):
            bench, result = _hotplug(tmp_path, monkeypatch, name, case, stage3=False, arrange=arrange)
            observed[name] = {"events": bench.events, "verdict": result.verdict}
        start, detach, attach = ("list",), ("detach", "8-2"), ("attach", "8-2")
        expected = {
            "cycle_retry": {"events": [start, detach, attach, attach, ("list",)], "verdict": "PASS"},
            "cycle_restore": {"events": [start, detach, attach, ("list",), attach], "verdict": "PASS"},
            "reorder": {"events": [start, ("detach", "8-1"), detach, ("sleep", 3), attach, ("sleep", 2),
                                   ("attach", "8-1"), ("restart",), ("list",)], "verdict": "PASS"},
        }
    assert observed == expected
