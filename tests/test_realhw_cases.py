"""realhw case 薄層單測（monkeypatch，不碰 docker/真板）。"""
from __future__ import annotations

import os
import subprocess
from pathlib import Path
from types import SimpleNamespace

from realhw import harness
from realhw.cases import p1_hotplug
import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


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
