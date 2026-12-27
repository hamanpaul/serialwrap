"""issue 414 分享實機案例的純邏輯測試；不接觸 COM、Tera Term、VM 或公網。

案例本身仍須在擁有者的 Windows 測試台執行；這裡只固定兩件事：沒有對應環境時是「環境不支援」，
以及每一種不該放行的觀測都不會變成 PASS。
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
from realhw.harness import Ctx

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))

from serialwrap_regression import core, preflight  # noqa: E402
from serialwrap_regression.cases import f10_share as case  # noqa: E402

pytestmark = [pytest.mark.core_portable]

CASES = {
    "f10-share-two-nat-same-screen": {"share_guest"},
    "f10-share-tera-term-opens-url": {"share_tera_term"},
    "f10-share-never-opens-other-com": {"share_io_trace"},
    "f10-share-busy-holder-and-takeover": {"share_tera_term", "share_other_user"},
    "f10-share-restores-after-any-ending": {"share_vm"},
}
BENCH = {
    "com": "COM5", "profile": "op3-template", "other_com": "COM6",
    "helper_argv": ["helper.exe"], "helper_actions": ["nat", "tera-term", "other-user", "io-trace", "vm"],
    "guest_argv": ["ssh", "guest", "serialwrap"],
}


def _excluded(cfg: dict, os_name: str) -> dict[str, str]:
    caps = preflight.share_missing_caps(cfg, os_name=os_name)
    selected, excluded = core.partition_for_run(
        core.build_case_dicts(core.load_registry(), cfg), set(CASES), allow_destructive=False, missing_caps=caps)
    assert {row["id"] for row in selected} | {row["id"] for row in excluded} == set(CASES)
    assert all(row["kind"] == "env_unsupported" and row["reason"].startswith("環境不支援") for row in excluded)
    return {row["id"]: row["reason_code"] for row in excluded}


@pytest.mark.memory_only
def test_cases_are_registered_for_the_issue():
    rows = {c.id: c for c in core.load_registry() if c.id in CASES}
    assert set(rows) == set(CASES)
    for cid, row in rows.items():
        assert (row.family, row.issues, set(row.requires)) == ("F10", ("#414",), {"share_bench", *CASES[cid]})


@pytest.mark.memory_only
@pytest.mark.parametrize("cfg,os_name", [
    ({}, "nt"), ({"share_bench": BENCH}, "posix"), ({"share_bench": {**BENCH, "com": "/dev/ttyS0"}}, "nt"),
    ({"share_bench": {**BENCH, "helper_argv": "helper.exe"}}, "nt"), ({"share_bench": {**BENCH, "profile": ""}}, "nt"),
])
def test_without_the_bench_every_case_is_unsupported(cfg, os_name):
    assert _excluded(cfg, os_name) == dict.fromkeys(CASES, "env_unsupported:share_bench")


@pytest.mark.memory_only
def test_each_missing_ability_only_excludes_the_cases_that_need_it():
    assert _excluded({"share_bench": BENCH}, "nt") == {}
    for change, lost in [
        ({"guest_argv": []}, "share_guest"), ({"other_com": ""}, "share_io_trace"),
        ({"helper_actions": ["nat", "other-user", "io-trace", "vm"]}, "share_tera_term"),
        ({"helper_actions": ["nat", "tera-term", "io-trace", "vm"]}, "share_other_user"),
        ({"helper_actions": ["nat", "tera-term", "other-user", "io-trace"]}, "share_vm"),
    ]:
        assert _excluded({"share_bench": {**BENCH, **change}}, "nt") == {
            cid: f"env_unsupported:{lost}" for cid, needs in CASES.items() if lost in needs}


@pytest.mark.memory_only
@pytest.mark.parametrize("entry", ["run_preflight", "_run_preflight_windows"])
def test_preflight_reports_the_missing_bench(monkeypatch, entry):
    from realhw import frontends, preflight as rp

    sw = SimpleNamespace(sessions=lambda: [], run=lambda *_a, **_k: {"ok": True, "_raw": "serialwrap 0.5.3", "version": "0.5.3"})
    monkeypatch.setattr(preflight, "_side_cli", lambda *_a: sw)
    monkeypatch.setattr(frontends, "frontend_capability", lambda _cfg: (True, ""))
    monkeypatch.setattr(rp, "evaluate", lambda _checks: (True, []))
    for name, value in {
        "resolve_serialwrap_exe": ("serialwrap", {}), "bench_lock_path": "", "acquire_benchlock": None, "_git_behind": 0,
        "_doctor_ok": True, "_leaked_daemons": [], "_other_pytest": False, "_state_polluted": False,
        "_external_testpilot": [], "cross_os_holder_check": ("unconfigured", None), "platform_missing_caps": {"usbipd": "cap_missing:usbipd"},
    }.items():
        monkeypatch.setattr(rp, name, lambda *_a, _value=value, **_k: _value)
    if entry == "run_preflight":
        monkeypatch.setattr(preflight, "os", SimpleNamespace(name="posix", path=preflight.os.path, close=lambda _fd: None))
    caps = getattr(preflight, entry)({"boards": []})["missing_caps"]
    assert caps["usbipd"] == "cap_missing:usbipd" and caps["share_bench"] == "env_unsupported:share_bench"


class _World:
    """測試台與受測產品的替身：``ok`` 時一切正常，其餘名稱各代表一種不該放行的觀測。"""

    def __init__(self, monkeypatch, tmp_path, fault: str = "ok") -> None:
        self.fault = fault
        self.answer = ""
        self.calls: list[tuple[str, ...]] = []
        self.busy: str | None = None
        self.ended = 0
        world = self

        class Share:
            def __init__(self, bench):
                self.bench = bench

            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                world.ended += 1

            def invitation(self):
                if world.fault == "never-takes-over":
                    raise case._BenchError("分享沒有在期限內公布連線碼")
                return {"ok": True, "connect_command": "serialwrap connect 'sw1:SECRET'", "console_url": "telnet://127.0.0.1:47005"}

            def published(self):
                return world.fault == "published-while-busy"

            def says(self, text, _timeout=0):
                shown = {"尚無法獨占": world.busy is not None and world.fault != "not-busy", "持有者未知": world.busy == "other-user",
                         "ttermpro": world.busy == "tera-term" and world.fault != "holder-unknown"}
                return shown[text]

        class Console:
            def __init__(self, url):
                assert url == "telnet://127.0.0.1:47005"

            def sees(self, text):
                return world.fault != "local-silent" and text == world.answer

            def close(self):
                pass

        monkeypatch.setattr(case, "_Share", Share)
        monkeypatch.setattr(case, "_Console", Console)
        monkeypatch.setattr(case._Bench, "act", lambda _self, *a, **_k: world.act(*a))
        monkeypatch.setattr(case._Bench, "guest", lambda _self, *a, stdin="": world.guest(*a, stdin=stdin))
        monkeypatch.setattr(case, "_until", lambda probe, _timeout=0: probe())
        real = case._sum
        monkeypatch.setattr(case, "_sum", lambda: self.expect(real()))
        sw = SimpleNamespace(run=lambda *_a: {"pid": 9})
        self.ctx = Ctx(cfg={"share_bench": BENCH, "serialwrap_exe": "serialwrap.exe"}, report_dir=tmp_path,
                       case_dir=tmp_path / "case", sw=sw, tmux=None, usbipd=None, systemd=None)

    def expect(self, pair):
        self.answer = pair[1]
        return pair

    def guest(self, *args, stdin=""):
        self.calls.append(args)
        if args[:2] == ("connect", "--code-stdin"):
            assert stdin == "sw1:SECRET\n"
            return {} if self.fault == "guest-refused" else {"ok": True, "code": "share-1"}
        if "list" in args:
            return {"sessions": [{"state": "ATTACHED" if self.fault == "not-ready" else "READY"}]}
        if "submit" in args:
            return {"cmd_id": "c1"}
        if "status" in args:
            return {"command": {"stdout": "" if self.fault == "remote-silent" else f"{self.answer}\r\n"}}
        return {"ok": True}

    def act(self, *action):
        self.calls.append(action)
        kind, what = action[:2]
        if kind == "nat":
            return {"host_to_guest": False, "guest_to_host": self.fault == "same-network"}
        if kind in ("tera-term", "other-user"):
            if what == "open-com":
                self.busy = kind
            elif what == "close":
                self.busy = None
            if what == "open-url":
                return {"handler": "putty.exe" if self.fault == "other-handler" else r"C:\T\ttermpro.exe", "version": "4.1" if self.fault == "old-tera-term" else "5.4"}
            return {"text": "" if self.fault == "screen-silent" else self.answer}
        if kind == "io-trace" and what == "stop":
            rows = [{"process": "serialwrapd.exe", "pid": 20, "com": "COM5"}, {"process": "helper.exe", "pid": 30, "com": "COM6"},
                    {"process": "serialwrapd.exe", "pid": 9, "com": "COM6"}]
            extra = {"opened-other": [{"process": "SerialWrapD.exe", "pid": 20, "com": "COM6", "result": "ACCESS DENIED"}]}
            return {"opens": rows[1:] if self.fault == "trace-misses-ours" else rows[:1] if self.fault == "trace-misses-other" else rows + extra.get(self.fault, [])}
        if kind == "vm":
            return self.vm(what)
        return {}

    def vm(self, what):
        clean = {"user_path": "P", "config": {"a": "1"}, "processes": ["explorer.exe"], "work_root": ["cloudflared.exe"], "com_openable": True}
        if what == "share-stop":
            return {"rc": 1 if self.fault == "stop-fails" else 0}
        if what != "snapshot":
            return {}
        self.snapshots = getattr(self, "snapshots", 0) + 1
        if self.snapshots % 2:
            return {**clean, "processes": ["serialwrapd.exe"]} if self.fault == "dirty-before" else clean
        return {**clean, "work_root": ["cloudflared.exe", "lock"], **{
            "path-changed": {"user_path": "Q"}, "config-changed": {"config": {"a": "2"}}, "process-left": {"processes": ["Cloudflared.exe"]},
            "file-left": {"work_root": ["share.json"]}, "com-held": {"com_openable": False}, "not-reported": {"processes": ["（未回報）"]},
        }.get(self.fault, {})}


@pytest.mark.memory_only
@pytest.mark.parametrize("cid,fault,verdict,code", [
    ("f10-share-two-nat-same-screen", "ok", "PASS", ""),
    ("f10-share-two-nat-same-screen", "same-network", "FAIL", "share_bench_failed"),
    ("f10-share-two-nat-same-screen", "guest-refused", "FAIL", "share_connect_failed"),
    ("f10-share-two-nat-same-screen", "not-ready", "FAIL", "share_not_ready"),
    ("f10-share-two-nat-same-screen", "remote-silent", "FAIL", "share_remote_output_missing"),
    ("f10-share-two-nat-same-screen", "local-silent", "FAIL", "share_local_screen_missing"),
    ("f10-share-tera-term-opens-url", "ok", "PASS", ""),
    ("f10-share-tera-term-opens-url", "other-handler", "FAIL", "share_bench_failed"),
    ("f10-share-tera-term-opens-url", "old-tera-term", "FAIL", "share_bench_failed"),
    ("f10-share-tera-term-opens-url", "screen-silent", "FAIL", "share_tera_term_no_rx"),
    ("f10-share-never-opens-other-com", "ok", "PASS", ""),
    ("f10-share-never-opens-other-com", "opened-other", "FAIL", "share_opened_other_com"),
    ("f10-share-never-opens-other-com", "trace-misses-ours", "FAIL", "share_bench_failed"),
    ("f10-share-never-opens-other-com", "trace-misses-other", "FAIL", "share_bench_failed"),
    ("f10-share-busy-holder-and-takeover", "ok", "PASS", ""),
    ("f10-share-busy-holder-and-takeover", "holder-unknown", "FAIL", "share_holder_unnamed"),
    ("f10-share-busy-holder-and-takeover", "published-while-busy", "FAIL", "share_published_while_busy"),
    ("f10-share-busy-holder-and-takeover", "never-takes-over", "FAIL", "share_no_takeover"),
    ("f10-share-busy-holder-and-takeover", "not-busy", "FAIL", "share_bench_failed"),
    ("f10-share-restores-after-any-ending", "ok", "PASS", ""),
    *[("f10-share-restores-after-any-ending", fault, "FAIL", "share_not_restored") for fault in
      ("stop-fails", "path-changed", "config-changed", "process-left", "file-left", "com-held", "not-reported")],
    ("f10-share-restores-after-any-ending", "dirty-before", "FAIL", "share_bench_failed"),
])
def test_only_a_complete_observation_passes(monkeypatch, tmp_path, cid, fault, verdict, code):
    world = _World(monkeypatch, tmp_path, fault)
    result = next(c for c in core.load_registry() if c.id == cid).run(world.ctx)
    assert (result.verdict, result.reason_code) == (verdict, code), result.reason
    assert result.verdict == "PASS" or result.category == ("environment" if code == "share_bench_failed" else "test")
    assert world.busy is None, "測試台占用的 COM 一定要放開"
    if cid.endswith("any-ending") and verdict == "PASS":
        assert sum(call[:2] == ("vm", "share-until") for call in world.calls) == 12, "四個階段乘三種結束方式"


# 分享行程的替身：依引數回覆；`share` 會等到 stop 檔出現才結束。
_PRODUCT = r'''
import json, os, sys, time
home, args = sys.argv[1], sys.argv[2:]
stop = os.path.join(home, "stop")
if args[:2] == ["share", "stop"]:
    open(stop, "w").close(); print(json.dumps({"ok": True}))
elif args[:1] == ["share"]:
    print("COM5 已取得，連線碼 sw1:SECRET", file=sys.stderr, flush=True)
    print(json.dumps({"ok": args[1] == "COM5", "error_code": "DEVICE_NOT_FOUND"}), flush=True)
    while args[1] == "COM5" and not os.path.exists(stop): time.sleep(0.02)
elif args[:1] == ["broken"]:
    print("not json")
else:
    print(json.dumps({"ok": args[0] != "refuse", "stdin": sys.stdin.read(), "echo": "sw1:SECRET"}))
'''


@pytest.mark.process_rpc
def test_share_process_is_always_stopped_and_the_code_is_never_recorded(tmp_path):
    script = tmp_path / "product.py"
    script.write_text(_PRODUCT, encoding="utf-8")
    argv = [sys.executable, str(script), str(tmp_path)]
    ctx = SimpleNamespace(cfg={"share_bench": {**BENCH, "helper_argv": argv, "guest_argv": argv}, "serialwrap_exe": "unused"})
    bench = case._Bench(ctx)
    bench.cli = argv
    with pytest.raises(RuntimeError, match="中途失敗"), bench.share() as share:
        assert share.invitation()["ok"] is True and share.says("已取得") and share.published()
        raise RuntimeError("中途失敗")
    assert share.proc.returncode == 0, "離開時由 share stop 結束，不留下行程"
    bench.com = "COM9"
    with pytest.raises(case._BenchError, match="DEVICE_NOT_FOUND"), bench.share() as share:
        share.invitation()
    assert bench.guest("connect", stdin="sw1:SECRET\n")["stdin"] == "sw1:SECRET\n"
    for action in ("refuse", "broken"):
        with pytest.raises(case._BenchError):
            bench.act(action, "x")
    assert "SECRET" not in "\n".join(bench.trail) and "sw1:<遮蔽>" in "\n".join(bench.trail)
    assert all(json.loads(line) for line in bench.trail)
