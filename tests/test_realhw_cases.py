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


# ---------------------------------------------------------------- v0.5.3 第二輪審查回歸（V053-dab4b0c-5：p1-con-busy）


def _b64_bytes(text: str) -> str:
    import base64

    return base64.b64encode(text.encode("utf-8")).decode("ascii")


@pytest.mark.core_portable
def test_v053_dab4b0c_5_p1_con_busy_waits_for_delayed_prompt_after_tx(tmp_path, monkeypatch):
    """V053-dab4b0c-5／T3：板子在 Enter 後延遲 >2s 才回 prompt；p1-con-busy 必須等到新 RX 輸出與新 prompt 才呼單次 interactive-open。"""
    import re
    from realhw.cases import p1_console

    clock = [0.0]

    def fake_monotonic() -> float:
        return clock[0]

    def fake_sleep(dt: float) -> None:
        clock[0] += dt

    monkeypatch.setattr(p1_console.time, "monotonic", fake_monotonic)
    monkeypatch.setattr(p1_console.time, "sleep", fake_sleep)

    sent_chunks: list[str] = []
    wal_records: list[dict] = []
    open_calls: list[float] = []
    prompt_delivered = [False]
    tx_sent_at: list[float] = []

    class FakeHuman:
        kind = "telnet"

        def open(self, _com: str) -> None:
            pass

        def alive(self) -> bool:
            return True

        def send_text(self, text: str) -> None:
            sent_chunks.append(text)

        def send_key(self, key: str) -> None:
            if key == "Enter":
                tx_sent_at.append(clock[0])
                cmd = "".join(sent_chunks)
                wal_records.append({
                    "seq": 101, "com": "COM0", "dir": "TX", "source": "human:minicom",
                    "payload_b64": _b64_bytes(cmd + "\r"),
                })

        def capture(self) -> str:
            return ""

        def close(self) -> None:
            pass

    def _deliver_up_to_now() -> None:
        if not tx_sent_at:
            return
        dt = clock[0] - tx_sent_at[0]
        cmd = "".join(sent_chunks)
        # 解析真實命令執行輸出（移除 POSIX 空引號拼接 '' / ""）
        m = re.search(r"echo\s+(.+)", cmd)
        expected_out = m.group(1).replace("''", "").replace('""', "") if m else "BUSYCHK"
        have = {r["seq"] for r in wal_records}
        if dt >= 0.4 and 102 not in have:
            wal_records.append({
                "seq": 102, "com": "COM0", "dir": "RX", "source": "device",
                "payload_b64": _b64_bytes(cmd + "\r\n"),
            })
        if dt >= 1.8 and 103 not in have:
            wal_records.append({
                "seq": 103, "com": "COM0", "dir": "RX", "source": "device",
                "payload_b64": _b64_bytes(f"{expected_out}\r\n[  12.345] bg kmsg\r\n"),
            })
        if dt >= 2.0 and 104 not in have:
            # 尚缺尾隨空白的半截提示符
            wal_records.append({
                "seq": 104, "com": "COM0", "dir": "RX", "source": "device",
                "payload_b64": _b64_bytes("root@prplOS:/#"),
            })
        if dt >= 2.2 and 105 not in have:
            wal_records.append({
                "seq": 105, "com": "COM0", "dir": "RX", "source": "device",
                "payload_b64": _b64_bytes(" "),
            })
            prompt_delivered[0] = True

    class FakeSw:
        def run(self, *args: str) -> dict:
            _deliver_up_to_now()
            if args[:2] == ("session", "console-list"):
                return {"ok": True, "consoles": [{"client_id": "c1", "interactive_owner": True}]}
            if args[:2] == ("wal", "current-seq"):
                return {"ok": True, "seq": wal_records[-1]["seq"] if wal_records else 100}
            if args[:2] == ("wal", "export"):
                from_seq = int(args[args.index("--from-seq") + 1]) if "--from-seq" in args else 0
                return {"ok": True, "records": [r for r in wal_records if r["seq"] > from_seq]}
            if args[:2] == ("session", "interactive-open"):
                open_calls.append(clock[0])
                if not prompt_delivered[0]:
                    # BC-27：prompt 尚未到達時 human 行仍在途，必須回 SESSION_BUSY
                    return {"ok": False, "error_code": "SESSION_BUSY", "detail": {"reason": "human_line_in_flight"}}
                return {"ok": False, "error_code": "SESSION_INTERACTIVE_BUSY"}
            return {"ok": True}

    ctx = SimpleNamespace(
        cfg={"timeouts": {"human_active_window_s": 60}},
        human=lambda *_a: FakeHuman(),
        sw=FakeSw(),
        note=lambda name, content: (tmp_path / name).write_text(content, encoding="utf-8") and name,
    )
    res = p1_console.p1_con_busy(ctx)
    assert res.verdict == "PASS", res
    assert len(open_calls) == 1, f"應在 prompt 結案後做原本的單次斷言，實際呼叫次數={len(open_calls)}"
    assert prompt_delivered[0], "interactive-open 呼叫前應已觀測到延後的 prompt"
    assert tx_sent_at and (open_calls[0] - tx_sent_at[0]) >= 2.2, (tx_sent_at, open_calls)


@pytest.mark.core_portable
def test_v053_dab4b0c_5_p1_con_busy_fails_when_prompt_never_arrives(tmp_path, monkeypatch):
    """V053-dab4b0c-5／T3：Enter 後輸出到達但 prompt 始終未回時，必須明確 FAIL 且不呼叫 interactive-open。"""
    from realhw.cases import p1_console

    clock = [0.0]
    monkeypatch.setattr(p1_console.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_console.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))

    wal_records: list[dict] = []
    open_calls: list[float] = []
    sent: list[str] = []

    class FakeHuman:
        kind = "telnet"
        def open(self, _com: str) -> None: pass
        def alive(self) -> bool: return True
        def send_text(self, text: str) -> None: sent.append(text)
        def send_key(self, key: str) -> None:
            if key == "Enter":
                wal_records.append({
                    "seq": 201, "com": "COM0", "dir": "TX", "source": "human:minicom",
                    "payload_b64": _b64_bytes("".join(sent) + "\r"),
                })
                wal_records.append({
                    "seq": 202, "com": "COM0", "dir": "RX", "source": "device",
                    "payload_b64": _b64_bytes("#####\r\nstill running...\r\n"),
                })
        def capture(self) -> str: return ""
        def close(self) -> None: pass

    class FakeSw:
        def run(self, *args: str) -> dict:
            if args[:2] == ("session", "console-list"):
                return {"ok": True, "consoles": [{"client_id": "c1", "interactive_owner": True}]}
            if args[:2] == ("wal", "current-seq"):
                return {"ok": True, "seq": 200}
            if args[:2] == ("wal", "export"):
                from_seq = int(args[args.index("--from-seq") + 1]) if "--from-seq" in args else 0
                return {"ok": True, "records": [r for r in wal_records if r["seq"] > from_seq]}
            if args[:2] == ("session", "interactive-open"):
                open_calls.append(clock[0])
                return {"ok": False, "error_code": "SESSION_INTERACTIVE_BUSY"}
            return {"ok": True}

    ctx = SimpleNamespace(
        cfg={"timeouts": {"human_active_window_s": 60}},
        human=lambda *_a: FakeHuman(),
        sw=FakeSw(),
        note=lambda name, content: (tmp_path / name).write_text(content, encoding="utf-8") and name,
    )
    res = p1_console.p1_con_busy(ctx)
    assert res.verdict == "FAIL", res
    assert res.reason_code == "human_line_not_completed", res
    assert open_calls == [], f"human 行未完成前不得呼叫 interactive-open：{open_calls}"


@pytest.mark.core_portable
@pytest.mark.parametrize(
    "line, expected",
    [
        ("root@prplOS:/# ", True),
        ("root@OpenWrt:~# ", True),
        ("root@Speedport Smart 4 Typ A:/# [ 42.1] kmsg", True),
        ("paul@op3:~$ ", True),
        ("/ # ", True),
        ("# ", True),
        ("$ ", True),
        ("root@prplOS:/#", False),  # 尚缺尾隨空白
        ("##### ", False),  # 裝飾線
        ("BUSYCHK_12345", False),
        ("[  12.345] eth0: link up", False),
    ],
)
def test_v053_dab4b0c_5_shell_prompt_matcher_covers_real_boards(line: str, expected: bool):
    """審查第 2 項：確認新 prompt 辨識規則涵蓋各實板提示符且不誤判裝飾線或半截提示符。"""
    from realhw.cases import p1_console

    assert bool(p1_console._SHELL_PROMPT_LINE_RE.match(line)) is expected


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
def test_v053_dab4b0c_6_p1_ho_cycle_empty_pids_falls_back_to_pane_tree_and_fails_if_unknown(tmp_path, monkeypatch):
    """V053-dab4b0c-6／T3：DEVICE_STILL_HELD 未帶 pids 時改等整個 pane 行程樹；兩者皆空則 fail-closed 不得固定 sleep。"""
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

    # 情境 B：pids=[] 且 pane_pid="" → 無法識別任何持有者 PID，直接 fail-closed
    class TmuxEmpty(TmuxA):
        def pane_pid(self, _ses: str) -> str: return ""

    killed_at.clear()
    released[0] = False
    attach_times.clear()
    ctx_b = SimpleNamespace(cfg={"timeouts": {"ready_wait_s": 5}}, tmux=TmuxEmpty(), sw=SwA(), note=lambda *_a: None)
    res_b = p1_handoff.p1_ho_cycle(ctx_b)
    assert res_b.verdict == "FAIL", res_b
    assert res_b.reason_code == "holder_pid_unknown", res_b
    assert len(attach_times) == 1, attach_times
