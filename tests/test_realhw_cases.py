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


# ---------------------------------------------------------------- v0.5.3 第四輪（V053-87074e6-2/3、5d631ff-4/5：p1-con-busy 只看 daemon 回覆）


class _BusyBench:
    """p1-con-busy 的替身工作台：假時鐘＋依腳本回覆 ``interactive-open``；案例不得讀 WAL 或查 profile。"""

    def __init__(self, monkeypatch, p1_console, replies, *, call_cost_s=0.0, timeout_after=None):
        self.clock = [0.0]
        self.replies = list(replies)  # 每次呼叫取一個；最後一個重複使用
        self.call_cost_s = call_cost_s
        self.timeout_after = timeout_after  # 第 N 次呼叫（1 起算）直接逾時
        self.open_calls: list[dict] = []
        self.forbidden: list[tuple] = []
        self.closed: list[str] = []
        self.typed: list[str] = []
        monkeypatch.setattr(p1_console.time, "monotonic", lambda: self.clock[0])
        monkeypatch.setattr(p1_console.time, "sleep", lambda dt: self.clock.__setitem__(0, self.clock[0] + dt))

    def ctx(self, tmp_path):
        bench = self

        class FakeHuman:
            kind = "telnet"
            def open(self, _com): pass
            def send_text(self, text): bench.typed.append(text)
            def send_key(self, key): bench.typed.append(f"<{key}>")
            def close(self): pass

        class FakeSw:
            def run(self, *args, timeout=30.0, **_kw):
                if args[:2] == ("session", "console-list"):
                    return {"ok": True, "consoles": [{"client_id": "c1", "interactive_owner": True}]}
                if args[:2] == ("session", "interactive-open"):
                    bench.open_calls.append({"at": bench.clock[0], "timeout": timeout, "args": args})
                    bench.clock[0] += bench.call_cost_s
                    if bench.timeout_after is not None and len(bench.open_calls) >= bench.timeout_after:
                        import subprocess
                        raise subprocess.TimeoutExpired(args, timeout)
                    idx = min(len(bench.open_calls) - 1, len(bench.replies) - 1)
                    return dict(bench.replies[idx])
                if args[:2] == ("session", "interactive-close"):
                    bench.closed.append(args[args.index("--interactive-id") + 1])
                    return {"ok": True}
                bench.forbidden.append(args)  # wal export、profile test、session 查詢等一律不該出現
                return {"ok": True}

            def session(self, _com):
                bench.forbidden.append(("session()",))
                return {}

        return SimpleNamespace(cfg={"timeouts": {}}, human=lambda *_a: FakeHuman(), sw=FakeSw(),
                               note=lambda name, content: None)


_BUSY = {"ok": False, "error_code": "SESSION_BUSY", "detail": {"reason": "human_line_in_flight"}}
_IBUSY = {"ok": False, "error_code": "SESSION_INTERACTIVE_BUSY"}


@pytest.mark.core_portable
def test_p1_con_busy_session_interactive_busy_passes_and_never_reads_wal_or_profile(tmp_path, monkeypatch):
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [_IBUSY])
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "PASS", res
    assert len(bench.open_calls) == 1
    assert bench.forbidden == [], f"案例不得讀 WAL、查 profile 或自行查 session：{bench.forbidden}"
    assert bench.closed == []


@pytest.mark.core_portable
@pytest.mark.parametrize("busy_reply", [
    {"ok": False, "error_code": "SESSION_BUSY", "detail": {"reason": "human_line_in_flight"}},
    {"ok": False, "error_code": "SESSION_BUSY"},
    {"ok": False, "error_code": "SESSION_BUSY", "detail": {}},
])
def test_p1_con_busy_waits_while_session_busy_then_passes_on_interactive_busy(tmp_path, monkeypatch, busy_reply):
    """先 BUSY 數次（含無原因）再 INTERACTIVE_BUSY：每次間隔 0.2s，最後 PASS。"""
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [busy_reply, busy_reply, busy_reply, _IBUSY])
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "PASS", res
    assert len(bench.open_calls) == 4
    gaps = [round(b["at"] - a["at"], 3) for a, b in zip(bench.open_calls, bench.open_calls[1:])]
    assert gaps == [0.2, 0.2, 0.2], gaps
    assert bench.forbidden == []


@pytest.mark.core_portable
def test_p1_con_busy_session_busy_until_deadline_fails_human_line_not_finished(tmp_path, monkeypatch):
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [_BUSY], call_cost_s=0.05)
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "FAIL" and res.reason_code == "human_line_not_completed", res
    assert "human 行沒有結束" in res.reason
    first = bench.open_calls[0]["at"]
    assert all(c["at"] - first < 30.0 for c in bench.open_calls), "期限後不得再呼叫"
    assert all(c["timeout"] <= 30.0 - (c["at"] - first) + 1e-9 for c in bench.open_calls)


@pytest.mark.core_portable
def test_p1_con_busy_ok_true_fails_and_lease_is_closed(tmp_path, monkeypatch):
    """agent 搶到操作權（ok=true）→ FAIL 並收回 lease；即使 error_code 欄位看起來像 busy 也不得 PASS。"""
    from realhw.cases import p1_console

    for reply in ({"ok": True, "interactive_id": "iid-1"},
                  {"ok": True, "interactive_id": "iid-2", "error_code": "SESSION_INTERACTIVE_BUSY"}):
        bench = _BusyBench(monkeypatch, p1_console, [reply])
        res = p1_console.p1_con_busy(bench.ctx(tmp_path))
        assert res.verdict == "FAIL" and res.reason_code == "busy_gate_bypassed", res
        assert bench.closed == [reply["interactive_id"]], bench.closed


@pytest.mark.core_portable
def test_p1_con_busy_ok_true_after_session_busy_also_fails(tmp_path, monkeypatch):
    """前幾次 BUSY、之後 human 行卡住使 agent 拿到 lease（ok=true）：FAIL 並收回。"""
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [_BUSY, _BUSY, {"ok": True, "interactive_id": "iid-9"}])
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "FAIL" and res.reason_code == "busy_gate_bypassed", res
    assert bench.closed == ["iid-9"]


@pytest.mark.core_portable
@pytest.mark.parametrize("reply", [
    {"ok": False, "error_code": "SESSION_NOT_FOUND"},
    {"ok": False, "error_code": "INTERACTIVE_EXPIRED"},
    {"ok": False, "error_code": "SESSION_BUSY", "detail": {"reason": "human_line_stuck"}},
    {"ok": False, "error_code": "SESSION_BUSY", "detail": "x"},
    {"_rc": 2, "_raw": "boom"},
    {},
])
def test_p1_con_busy_other_reply_fails_with_raw_reply(tmp_path, monkeypatch, reply):
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [reply])
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "FAIL" and res.reason_code == "busy_gate_unexpected_reply", res
    assert repr(reply) in res.reason, res.reason
    assert len(bench.open_calls) == 1, "未知回覆不得重試"


@pytest.mark.core_portable
def test_p1_con_busy_call_timeout_never_exceeds_remaining_budget(tmp_path, monkeypatch):
    """逐次核對：每次呼叫的逾時都不超過當下剩餘時間；剩 0.1s 時的呼叫逾時 → FAIL（不拋例外）。"""
    from realhw.cases import p1_console

    # 每次呼叫耗時 9.95s：第 3 次呼叫開始時剩 30-29.85=0.15 → 再等 0.2 不得超過剩餘，剩 0.1 時再呼叫即逾時。
    bench = _BusyBench(monkeypatch, p1_console, [_BUSY], call_cost_s=9.95, timeout_after=4)
    res = p1_console.p1_con_busy(bench.ctx(tmp_path))
    assert res.verdict == "FAIL", res
    first = bench.open_calls[0]["at"]
    for call in bench.open_calls:
        assert call["timeout"] <= 30.0 - (call["at"] - first) + 1e-9, call
    assert res.reason_code in ("interactive_open_timeout", "human_line_not_completed"), res


@pytest.mark.core_portable
def test_p1_con_busy_call_with_only_tenth_second_left_is_bounded_and_timeout_fails(tmp_path, monkeypatch):
    from realhw.cases import p1_console


    clock = [0.0]
    monkeypatch.setattr(p1_console.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_console.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))
    seen: list[float] = []

    class Sw:
        def run(self, *args, timeout=30.0, **_kw):
            import subprocess
            seen.append(timeout)
            if len(seen) == 1:
                clock[0] = 29.7  # 第一次回覆後剩 0.3s，睡 0.2s 後剩 0.1s
                return dict(_BUSY)
            raise subprocess.TimeoutExpired(args, timeout)

    passed, diag = p1_console._busy_probe(SimpleNamespace(sw=Sw()))
    assert passed is False and diag["reason_code"] == "interactive_open_timeout", diag
    assert seen[0] == 30.0 and 0 < seen[1] <= 0.1 + 1e-9, seen


@pytest.mark.core_portable
@pytest.mark.parametrize("arrive_at", [30.11, 31.0])
def test_p1_con_busy_refusal_processed_after_deadline_fails_not_passes(monkeypatch, arrive_at):
    """V053-3d2ea9a-1：最後一次呼叫正常返回，但拒絕回覆到達判定點時已逾 30 秒 → FAIL，保留原始回覆。"""
    from realhw.cases import p1_console

    clock = [0.0]
    monkeypatch.setattr(p1_console.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_console.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))
    seen: list[float] = []

    class Sw:
        def run(self, *args, timeout=30.0, **_kw):
            seen.append(timeout)
            if len(seen) == 1:
                clock[0] = 29.7
                return dict(_BUSY)
            clock[0] = arrive_at  # 呼叫在剩餘時間內返回，但呼叫端恢復排程時已逾期
            return dict(_IBUSY)

    passed, diag = p1_console._busy_probe(SimpleNamespace(sw=Sw()))
    assert passed is False, diag
    assert diag["reason_code"] == "human_line_not_completed", diag
    assert diag["reply"] == _IBUSY and diag["elapsed_s"] >= 30.0, diag
    assert seen[1] <= 0.1 + 1e-9, seen


@pytest.mark.core_portable
def test_p1_con_busy_refusal_exactly_at_deadline_still_passes(monkeypatch):
    """邊界：拒絕回覆恰在截止時間內（< 30s）到達仍 PASS，不誤殺。"""
    from realhw.cases import p1_console

    clock = [0.0]
    monkeypatch.setattr(p1_console.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_console.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))
    n = [0]

    class Sw:
        def run(self, *args, timeout=30.0, **_kw):
            n[0] += 1
            if n[0] == 1:
                clock[0] = 29.7
                return dict(_BUSY)
            clock[0] = 29.99
            return dict(_IBUSY)

    passed, diag = p1_console._busy_probe(SimpleNamespace(sw=Sw()))
    assert passed is True, diag


@pytest.mark.core_portable
def test_p1_con_busy_removed_wal_and_profile_helpers():
    """V053-87074e6-2/3：案例不再自己解析 WAL 或 prompt 規則。"""
    from realhw.cases import p1_console

    for name in ("_wait_human_line_complete", "_profile_prompt_matcher", "_decode_wal_payload", "PromptRuleUnavailable"):
        assert not hasattr(p1_console, name), name


@pytest.mark.core_portable
def test_p1_con_busy_still_requires_minicom_attached_before_typing(tmp_path, monkeypatch):
    """送出按鍵前照舊確認 console 已取得 raw interactive ownership；沒接上就不打字。"""
    from realhw.cases import p1_console

    bench = _BusyBench(monkeypatch, p1_console, [_IBUSY])
    ctx = bench.ctx(tmp_path)
    ctx.sw.run_orig = ctx.sw.run
    ctx.sw.run = lambda *a, **k: ({"ok": True, "consoles": []} if a[:2] == ("session", "console-list") else ctx.sw.run_orig(*a, **k))
    res = p1_console.p1_con_busy(ctx)
    assert res.verdict == "FAIL" and res.reason_code == "raw_ownership_not_granted", res
    assert [t for t in bench.typed if t != "<C-u>"] == []
    assert bench.open_calls == []


# ---------------------------------------------------------------- v0.5.3 第二輪審查回歸（V053-dab4b0c-6：p1-ho-cycle）


@pytest.mark.core_portable
def test_v053_dab4b0c_6_p1_ho_cycle_waits_for_actual_tty_holder_after_pane_exits(tmp_path, monkeypatch):
    """V053-dab4b0c-6／T3／T5：pane PID（sh）先退出、真正持有 tty 的子行程（minicom）延後 3s 才退出；不 mock 等待函式本身。"""
    from realhw.cases import p1_handoff

    clock = [0.0]
    killed_at: list[float] = []
    attach_times: list[float] = []

    monkeypatch.setattr(p1_handoff.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_handoff.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))

    pane_pid = 1000
    holder_pid = 1005
    bystander_pid = 9999

    def proc_state(pid: int) -> str | None:
        if pid == bystander_pid:
            return "S"
        if not killed_at:
            return "S" if pid in (pane_pid, holder_pid) else None
        dt = clock[0] - killed_at[0]
        if pid == pane_pid:
            return None  # pane shell 立刻退出
        if pid == holder_pid:
            if dt < 3.0:
                return "S"  # minicom 尚在關閉 tty
            if dt < 3.4:
                return "Z"  # zombie：fd 已關
            return None
        return None

    def fake_ppid_map() -> dict[int, int]:
        if not killed_at:
            return {pane_pid: 1, holder_pid: pane_pid, bystander_pid: 1}
        return {holder_pid: 1, bystander_pid: 1} if proc_state(holder_pid) is not None else {bystander_pid: 1}

    def fake_kill(pid: int, sig: int) -> None:
        assert sig == 0
        if proc_state(pid) is None:
            raise ProcessLookupError(3, "No such process")

    monkeypatch.setattr(p1_handoff.os, "kill", fake_kill)
    if hasattr(p1_handoff, "_read_ppid_map"):
        monkeypatch.setattr(p1_handoff, "_read_ppid_map", fake_ppid_map)
    if hasattr(p1_handoff, "_pid_state"):
        monkeypatch.setattr(p1_handoff, "_pid_state", proc_state)
    # 本次 minicom（holder_pid）確實持有該 tty：以 /proc/<pid>/fd 的觀測替身提供
    monkeypatch.setattr(p1_handoff, "_pane_holder_pids", lambda _pane, _dev: {holder_pid})

    class FakeTmux:
        def name(self, tag: str) -> str:
            return f"ses-{tag}"

        def new(self, _ses: str, _cmd: str) -> None:
            pass

        def pane_pid(self, _ses: str) -> str:
            return str(pane_pid)

        def kill(self, _ses: str) -> None:
            killed_at.append(clock[0])

    released = [False]
    attach_calls = [0]

    class FakeSw:
        def session(self, com: str) -> dict:
            st = "RELEASED" if (com == "COM1" and released[0]) else "READY"
            return {"attached_real_path": "/nonexistent/fake-tty-com1", "state": st}

        def run(self, *args: str) -> dict:
            if args[:2] == ("device", "release"):
                released[0] = True
                return {"ok": True}
            if args[:2] == ("device", "attach"):
                attach_calls[0] += 1
                attach_times.append(clock[0])
                if "--force" in args:
                    released[0] = False
                    return {"ok": True}
                # 只要真正持有 tty 的 holder_pid 仍存活（非 zombie），daemon 就會回 DEVICE_STILL_HELD
                if proc_state(holder_pid) not in (None, "Z"):
                    return {
                        "ok": False,
                        "error_code": "DEVICE_STILL_HELD",
                        "pids": [holder_pid],
                        "holder_unknown": False,
                    }
                released[0] = False
                return {"ok": True}
            return {"ok": True}

        def wait_state(self, com: str, want: str, timeout_s: float = 60.0) -> bool:
            return self.session(com).get("state") == want

    ctx = SimpleNamespace(
        cfg={"timeouts": {"ready_wait_s": 5}},
        tmux=FakeTmux(),
        sw=FakeSw(),
        note=lambda name, content: (tmp_path / name).write_text(content, encoding="utf-8") and name,
    )
    res = p1_handoff.p1_ho_cycle(ctx)
    assert res.verdict == "PASS", res
    assert attach_calls[0] == 2, attach_calls
    assert killed_at and (attach_times[1] - killed_at[0]) >= 3.0, (killed_at, attach_times)


@pytest.mark.core_portable
def test_v053_dab4b0c_6_p1_ho_cycle_timeout_reports_still_alive_holder_pid(tmp_path, monkeypatch):
    """V053-dab4b0c-6／T3：外部持有者逾時未退出時，必須明確 FAIL 並報出仍在的 PID，不得送出第二次 attach。"""
    from realhw.cases import p1_handoff

    clock = [0.0]
    monkeypatch.setattr(p1_handoff.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_handoff.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))

    pane_pid = 2000
    holder_pid = 2005
    killed = [False]

    def proc_state(pid: int) -> str | None:
        if pid == pane_pid:
            return None if killed[0] else "S"
        if pid == holder_pid:
            return "S"  # 永遠不退出
        return None

    if hasattr(p1_handoff, "_read_ppid_map"):
        monkeypatch.setattr(p1_handoff, "_read_ppid_map", lambda: {pane_pid: 1, holder_pid: pane_pid})
    if hasattr(p1_handoff, "_pid_state"):
        monkeypatch.setattr(p1_handoff, "_pid_state", proc_state)
    monkeypatch.setattr(p1_handoff, "_pane_holder_pids", lambda _pane, _dev: {holder_pid})
    monkeypatch.setattr(
        p1_handoff.os,
        "kill",
        lambda pid, sig: None if proc_state(pid) is not None else (_ for _ in ()).throw(ProcessLookupError()),
    )

    class FakeTmux:
        def name(self, tag: str) -> str: return f"ses-{tag}"
        def new(self, _ses: str, _cmd: str) -> None: pass
        def pane_pid(self, _ses: str) -> str: return str(pane_pid)
        def kill(self, _ses: str) -> None: killed[0] = True

    released = [False]
    non_force_attaches = [0]

    class FakeSw:
        def session(self, com: str) -> dict:
            st = "RELEASED" if (com == "COM1" and released[0]) else "READY"
            return {"attached_real_path": "/nonexistent/fake-tty-com1", "state": st}

        def run(self, *args: str) -> dict:
            if args[:2] == ("device", "release"):
                released[0] = True
                return {"ok": True}
            if args[:2] == ("device", "attach"):
                if "--force" in args:
                    released[0] = False
                    return {"ok": True}
                non_force_attaches[0] += 1
                return {"ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [holder_pid], "holder_unknown": False}
            return {"ok": True}

        def wait_state(self, com: str, want: str, timeout_s: float = 60.0) -> bool:
            return self.session(com).get("state") == want

    ctx = SimpleNamespace(
        cfg={"timeouts": {"ready_wait_s": 5}},
        tmux=FakeTmux(),
        sw=FakeSw(),
        note=lambda name, content: (tmp_path / name).write_text(content, encoding="utf-8") and name,
    )
    res = p1_handoff.p1_ho_cycle(ctx)
    assert res.verdict == "FAIL", res
    assert res.reason_code == "holder_exit_timeout", res
    assert str(holder_pid) in res.reason, res
    assert non_force_attaches[0] == 1, f"holder 逾時仍在時不得繼續第二次 attach：{non_force_attaches}"


@pytest.mark.core_portable
def test_v053_dab4b0c_6_p1_ho_cycle_empty_pids_uses_observed_holder_and_fails_if_unproven(tmp_path, monkeypatch):
    """V053-dab4b0c-6／T3：DEVICE_STILL_HELD 未帶 pids 時改等先前已觀測持有該 tty 的 PID；觀測不到任何持有者則 fail-closed。"""
    from realhw.cases import p1_handoff

    clock = [0.0]
    monkeypatch.setattr(p1_handoff.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_handoff.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))

    # 情境 A：pids=[] 但 pane_tree 有子行程 3005，3000 先退、3005 延後 2s 退 → 仍等 3005 後 PASS
    killed_at: list[float] = []
    attach_times: list[float] = []

    def state_a(pid: int) -> str | None:
        if not killed_at:
            return "S" if pid in (3000, 3005) else None
        if pid == 3000:
            return None
        if pid == 3005:
            return "S" if (clock[0] - killed_at[0]) < 2.0 else None
        return None

    if hasattr(p1_handoff, "_read_ppid_map"):
        monkeypatch.setattr(p1_handoff, "_read_ppid_map", lambda: {3000: 1, 3005: 3000})
    if hasattr(p1_handoff, "_pid_state"):
        monkeypatch.setattr(p1_handoff, "_pid_state", state_a)
    # 本次 minicom（3005）持有 tty；pane_pid 取不到時觀測不到任何持有者
    monkeypatch.setattr(p1_handoff, "_pane_holder_pids", lambda pane, _dev: {3005} if pane else set())
    monkeypatch.setattr(
        p1_handoff.os,
        "kill",
        lambda pid, sig: None if state_a(pid) is not None else (_ for _ in ()).throw(ProcessLookupError()),
    )

    class TmuxA:
        def name(self, tag: str) -> str: return f"ses-{tag}"
        def new(self, _ses: str, _cmd: str) -> None: pass
        def pane_pid(self, _ses: str) -> str: return "3000"
        def kill(self, _ses: str) -> None: killed_at.append(clock[0])

    released = [False]

    class SwA:
        def session(self, com: str) -> dict:
            return {"attached_real_path": "/nonexistent/tty", "state": "RELEASED" if (com == "COM1" and released[0]) else "READY"}
        def run(self, *args: str) -> dict:
            if args[:2] == ("device", "release"):
                released[0] = True
                return {"ok": True}
            if args[:2] == ("device", "attach"):
                if "--force" in args:
                    released[0] = False
                    return {"ok": True}
                attach_times.append(clock[0])
                if state_a(3005) is not None:
                    return {"ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [], "holder_unknown": True}
                released[0] = False
                return {"ok": True}
            return {"ok": True}
        def wait_state(self, com: str, want: str, timeout_s: float = 60.0) -> bool:
            return self.session(com).get("state") == want

    ctx_a = SimpleNamespace(cfg={"timeouts": {"ready_wait_s": 5}}, tmux=TmuxA(), sw=SwA(), note=lambda *_a: None)
    res_a = p1_handoff.p1_ho_cycle(ctx_a)
    assert res_a.verdict == "PASS", res_a
    assert killed_at and (attach_times[1] - killed_at[0]) >= 2.0, (killed_at, attach_times)

    # 情境 B：pane_pid="" → 觀測不到本次 minicom 持有 tty，在交接開始之前就 fail-closed（V053-5d631ff-6）
    class TmuxEmpty(TmuxA):
        def pane_pid(self, _ses: str) -> str: return ""

    killed_at.clear()
    released[0] = False
    attach_times.clear()
    ctx_b = SimpleNamespace(cfg={"timeouts": {"ready_wait_s": 5}}, tmux=TmuxEmpty(), sw=SwA(), note=lambda *_a: None)
    res_b = p1_handoff.p1_ho_cycle(ctx_b)
    assert res_b.verdict == "FAIL", res_b
    assert res_b.reason_code == "minicom_not_holding_tty", res_b
    assert attach_times == [], f"證明不了 minicom 持有 tty 時不得開始交接：{attach_times}"


def _handoff_bench(monkeypatch, p1_handoff, *, observed, rpc_pids, bystander_exit_s=5.0):
    """p1-ho-cycle 的替身工作台：``observed`` 為本次 minicom 實際持有 tty 的 PID 集合（可為空＝minicom 沒開到 tty）；
    另有一個旁觀行程 9999 持有同一個 tty，``bystander_exit_s`` 秒後自行退出。"""
    clock = [0.0]
    monkeypatch.setattr(p1_handoff.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_handoff.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))
    killed: list[float] = []
    attaches: list[float] = []
    bystander = 9999

    def state(pid: int):
        if pid == bystander:
            return "S" if clock[0] < bystander_exit_s else None
        if pid in observed:
            return None if killed else "S"
        return None

    monkeypatch.setattr(p1_handoff, "_pid_state", state)
    monkeypatch.setattr(p1_handoff, "_read_ppid_map", lambda: {1000: 1, **{pid: 1000 for pid in observed}})
    monkeypatch.setattr(p1_handoff, "_pane_holder_pids", lambda _pane, _dev: set(observed))
    released = [False]

    class Tmux:
        def name(self, tag): return f"ses-{tag}"
        def new(self, _ses, _cmd): pass
        def pane_pid(self, _ses): return "1000"
        def kill(self, _ses): killed.append(clock[0])

    class Sw:
        def session(self, com):
            return {"attached_real_path": "/dev/ttyUSB-fake", "state": "RELEASED" if (com == "COM1" and released[0]) else "READY"}

        def run(self, *args, **_kw):
            if args[:2] == ("device", "release"):
                released[0] = True
            elif args[:2] == ("device", "attach"):
                if "--force" in args:
                    released[0] = False
                    return {"ok": True}
                attaches.append(clock[0])
                if state(bystander) is not None or any(state(p) is not None for p in observed):
                    return {"ok": False, "error_code": "DEVICE_STILL_HELD", "pids": list(rpc_pids), "holder_unknown": False}
                released[0] = False
            return {"ok": True}

        def wait_state(self, com, want, timeout_s=60.0):
            return self.session(com).get("state") == want

    notes: dict[str, str] = {}
    ctx = SimpleNamespace(cfg={"timeouts": {"ready_wait_s": 5}}, tmux=Tmux(), sw=Sw(),
                          note=lambda name, content: notes.__setitem__(name, content))
    return ctx, attaches, killed, notes


@pytest.mark.core_portable
def test_v053_5d631ff_6_minicom_never_opened_tty_fails_even_if_bystander_holder_exits(monkeypatch):
    """V053-5d631ff-6：本次 minicom 沒開到 tty、旁觀行程恰好持有並在期限內退出時，不得 PASS；寫明證明不了，且不開始交接。"""
    from realhw.cases import p1_handoff

    ctx, attaches, _killed, notes = _handoff_bench(monkeypatch, p1_handoff, observed=set(), rpc_pids=[9999])
    res = p1_handoff.p1_ho_cycle(ctx)
    assert res.verdict == "FAIL" and res.reason_code == "minicom_not_holding_tty", res
    assert "無法證明" in res.reason and "/dev/ttyUSB-fake" in res.reason, res.reason
    assert attaches == [], "證明不了 minicom 持有 tty 時不得開始交接（attach）"
    assert '"observed_holder_pids": []' in notes["minicom-holder.json"], notes


@pytest.mark.core_portable
def test_v053_5d631ff_6_rpc_pids_must_match_observed_minicom_holder(monkeypatch):
    """V053-5d631ff-6：DEVICE_STILL_HELD.pids 與本次 minicom 的已觀測持有者沒有交集時，不接受旁觀 PID 當成功證據。"""
    from realhw.cases import p1_handoff

    ctx, attaches, _killed, _notes = _handoff_bench(monkeypatch, p1_handoff, observed={1005}, rpc_pids=[9999])
    res = p1_handoff.p1_ho_cycle(ctx)
    assert res.verdict == "FAIL" and res.reason_code == "holder_pid_mismatch", res
    assert "9999" in res.reason and "1005" in res.reason, res.reason
    assert len(attaches) == 1, f"不得在對不上持有者時繼續第二次 attach：{attaches}"


@pytest.mark.core_portable
def test_v053_5d631ff_6_observed_holder_passes_when_rpc_pids_agree_or_absent(monkeypatch):
    """V053-5d631ff-6：已觀測持有者與 RPC 相符（或 RPC 沒給 pids）時，原本的交接流程照常 PASS，斷言不放寬。"""
    from realhw.cases import p1_handoff

    for rpc_pids in ([1005], [1005, 9999], []):
        ctx, attaches, killed, _ = _handoff_bench(monkeypatch, p1_handoff, observed={1005}, rpc_pids=rpc_pids,
                                                   bystander_exit_s=0.0)
        res = p1_handoff.p1_ho_cycle(ctx)
        assert res.verdict == "PASS", (rpc_pids, res)
        assert len(attaches) == 2 and killed, (rpc_pids, attaches, killed)


@pytest.mark.core_portable
def test_v053_5d631ff_6_resolve_holder_pids_rules():
    """V053-5d631ff-6：等待對象只來自已觀測集合；有 RPC pids 就必須有交集，不退回整個 pane 樹或旁觀 PID。"""
    from realhw.cases import p1_handoff

    assert p1_handoff._resolve_holder_pids([1005], {1000, 1005}) == ([1000, 1005], None)
    assert p1_handoff._resolve_holder_pids([], {1005}) == ([1005], None)
    assert p1_handoff._resolve_holder_pids(None, {1005}) == ([1005], None)
    pids, err = p1_handoff._resolve_holder_pids([9999], {1000, 1005})
    assert pids == [] and err and "9999" in err
    pids, err = p1_handoff._resolve_holder_pids([1005], set())
    assert pids == [] and err
