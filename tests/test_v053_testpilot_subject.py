"""0.5.3 工作線 A6 的 C6、C7、C8：受測端點、候選安裝包與受測物身分。

依據：``docs/rust-refactor/reviews/rulings/v053.md``「TestPilot 與實機案例（A6）」。沿用
``tests/test_stage3_l23_producers.py`` 的測試台：``subprocess.run`` 由 ``ProcTable`` 攔截並記錄，不執行任何程式；
只有 ``remote_tunnel_test.sh`` 那兩格會真的跑 bash，``docker`` 換成記錄參數的假程式。
"""
from __future__ import annotations

import dataclasses
import base64
import hashlib
import importlib
import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "tests"))
sys.path.insert(0, str(REPO_ROOT / "regression"))
sys.path.insert(0, str(REPO_ROOT / "reliability"))

import test_stage3_l23_producers as l23  # noqa: E402
from realhw import frontends, harness  # noqa: E402
from realhw import preflight as realhw_preflight  # noqa: E402
from realhw.cases import p0, remote  # noqa: E402

RESOURCE_AUDIT_WAIVERS = {
    "interactive_desktop": "只把 tmux 當設定字串與替身 argv 比對；子程序全由替身攔截，從不啟動 tmux",
}
ENDPOINT = "/run/sw-v053-side/serialwrapd.sock"
FINGERPRINT = hashlib.sha256(b"pd-daemon\n").hexdigest()[:12]
_REAL_TOOLS_MISSING = realhw_preflight._tools_missing
_REAL_CAPS = realhw_preflight.platform_missing_caps


def _rust_manifest(bundle: Path, **daemon) -> None:
    """把測試台的最小 manifest 補成 0.5.x 正式包的形狀（stage 3、Python daemon 已退役）。"""
    path = bundle / "release-manifest.json"
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc.update(stage="3", retirement={"python_daemon": "removed"}, bundle_version=l23.DAEMON_VERSION)
    doc["components"]["daemon"].update({"implementation": "rust", "version": l23.DAEMON_VERSION,
                                        "code_fingerprint": FINGERPRINT, **daemon})
    path.write_text(json.dumps(doc), encoding="utf-8")


def _copy_bundle(source: Path, target: Path) -> Path:
    import shutil

    shutil.copytree(source, target)
    return target


@pytest.fixture
def bench(tmp_path, monkeypatch):
    state = l23._install_bench(tmp_path, monkeypatch)
    _rust_manifest(state.bundle)
    _status(state)
    return state


def _status(bench, **over) -> None:
    doc = {"ok": True, "running": True, "pid": l23.START_PID, "version": l23.DAEMON_VERSION,
           "code_fingerprint": FINGERPRINT, "wal": {"healthy": True}, **over}
    bench.procs.status_queue = [(0, doc)]


# ---------------------------------------------------------------- 三個入口的驅動


def _reliability_doc(bench, **section) -> dict:
    return {"testbed": {"name": "b", "devices": {
        "DUT": {"selector": "TEST0", "alias": "pd-dut", "serial": "pd-0", "platform": "shell"}},
        "serialwrap_reliability": {
            "serialwrap_exe": str(bench.cli), "bench_lock_path": str(bench.root / "bench.lock"),
            "human_frontend": "tmux", "usbipd_exe": "", "win_serialwrap_exe": "", "tmux_prefix": "realhw-pd",
            "timeouts": {"ready_wait_s": 1, "reboot_wait_s": 1}, **section}}}


@pytest.fixture
def plugins(bench, monkeypatch):
    """以最小 ``testpilot.api`` 替身載入兩個 plugin；結束時還原 ``sys.modules``。"""
    l23._stub_testpilot_api(monkeypatch)
    loaded = {}
    saved = {}
    for package in ("serialwrap_regression", "serialwrap_reliability"):
        name = f"{package}.plugin"
        package_mod = importlib.import_module(package)
        saved[name] = (sys.modules.pop(name, None), package_mod.__dict__.pop("plugin", None), package_mod)
        loaded[package] = importlib.import_module(name)
    l23._wire_plugin(loaded["serialwrap_regression"], monkeypatch)
    yield loaded
    for name, (module, attribute, package_mod) in saved.items():
        sys.modules.pop(name, None)
        package_mod.__dict__.pop("plugin", None)
        if module is not None:
            sys.modules[name] = module
        if attribute is not None:
            package_mod.plugin = attribute


def _new_plugin(plugins, bench, producer, **cfg):
    if producer == "regression":
        l23._write_yaml(bench.plugin_dir / "testbed.yaml.example", l23._testbed_doc(bench, **cfg))
        plugin = plugins["serialwrap_regression"].Plugin()
    else:
        l23._write_yaml(bench.plugin_dir / "testbed.yaml.example", _reliability_doc(bench, **cfg))
        plugin = plugins["serialwrap_reliability"].Plugin()
    plugin.plugin_root = bench.plugin_dir
    return plugin


def _drive(plugin, bench, case_ids):
    """依 TestPilot 的順序跑完一輪，回傳 (report.json 內容, report.md 內容)。"""
    try:
        prepared = plugin.prepare_run(list(case_ids))
        for case in prepared.cases:
            plugin.setup_env(case, None)
            steps = {step["id"]: plugin.execute_step(case, step, None) for step in case["steps"]}
            plugin.evaluate(case, {"steps": steps})
            plugin.teardown(case, None)
        plugin.create_reporter().build_reports(SimpleNamespace(
            artifacts=prepared.artifacts, artifact_dir=bench.root / "artifacts", fw_ver="", run_id="r", cases=[]))
        report_dir = Path(plugin.ctx.report_dir)
        return (json.loads((report_dir / "report.json").read_text(encoding="utf-8")),
                (report_dir / "report.md").read_text(encoding="utf-8"))
    finally:
        _close_lock(plugin)


def _close_lock(plugin) -> None:
    fd = getattr(plugin, "_benchlock_fd", None)
    if fd is not None:
        os.close(fd)
        plugin._benchlock_fd = None


def _programs(bench) -> set[str]:
    return {os.path.basename(call["argv"][0]) for call in bench.procs.calls if call["argv"]}


def _strays(bench) -> list[list[str]]:
    """會連 daemon 卻沒有帶本側端點的 serialwrap CLI 呼叫。"""
    out = []
    for call in bench.procs.calls:
        argv = call["argv"]
        if os.path.basename(argv[0]).startswith("serialwrap") and ENDPOINT not in argv:
            out.append(argv)
    return out


# ---------------------------------------------------------------- C6：reliability plugin 的受測端點


def _one_case(monkeypatch, run):
    case = next(item for item in harness.REGISTRY if item.id == "p0-selftest")
    monkeypatch.setattr(harness, "REGISTRY", [dataclasses.replace(case, run=run)])
    return case.id


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("outcome", ["pass", "raise"])
def test_c6_endpoint_run_never_touches_the_host_daemon(bench, plugins, monkeypatch, outcome):
    """設了 ``endpoint``：preflight、案例、重啟、案例丟例外、板子要恢復的收尾、報告，都不呼叫 sudo／systemctl，
    而且每次 serialwrap CLI 都帶本側端點。工具檢查與能力判定用真的那兩支。"""
    monkeypatch.setattr(realhw_preflight, "_tools_missing", _REAL_TOOLS_MISSING)
    monkeypatch.setattr(realhw_preflight, "platform_missing_caps", _REAL_CAPS)
    monkeypatch.setattr(realhw_preflight.shutil, "which", lambda name: f"/bin/{name}")
    monkeypatch.setattr("time.sleep", lambda _s: None)
    seen = {}

    def run(ctx):
        seen["pid"] = ctx.systemd.main_pid()
        seen["restart"] = ctx.systemd.restart()
        ctx.human("probe", "minicom").open("TEST0")
        _status(bench, pid=l23.START_PID)
        if outcome == "raise":
            raise RuntimeError("案例內例外")
        return harness.CaseResult("PASS")

    original = bench.procs.answer
    ready = {"value": True}

    def answer(argv):
        if bench.procs.cli_words(argv)[:2] == ["session", "list"] and seen and ready["value"]:
            ready["value"] = False   # 案例後第一次查詢非 READY：逼收尾走恢復路徑
            return 0, json.dumps({"ok": True, "sessions": [{"com": "TEST0", "state": "DETACHED"}]})
        return original(argv)

    monkeypatch.setattr(bench.procs, "answer", answer)
    case_id = _one_case(monkeypatch, run)
    plugin = _new_plugin(plugins, bench, "reliability", endpoint=ENDPOINT)
    report, _md = _drive(plugin, bench, [case_id])

    assert [row["verdict"] for row in report["results"]] == ["PASS" if outcome == "pass" else "FAIL"]
    assert seen["pid"] == l23.START_PID
    assert _programs(bench) & {"sudo", "systemctl"} == set()
    assert _strays(bench) == []
    launched = [call["argv"][-1] for call in bench.procs.calls if call["argv"][:2] == ["tmux", "new-session"]]
    assert launched and all(ENDPOINT in command for command in launched), launched


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c6_standalone_run_is_unchanged(bench, plugins, monkeypatch):
    """沒有 ``endpoint``：照舊用部署的 daemon 與 systemd 驅動。"""
    seen = {}
    case_id = _one_case(monkeypatch, lambda ctx: seen.update(kind=type(ctx.systemd).__name__)
                        or harness.CaseResult("PASS"))
    _drive(_new_plugin(plugins, bench, "reliability"), bench, [case_id])
    assert seen == {"kind": "Systemd"}
    assert all("--endpoint" not in call["argv"] for call in bench.procs.calls)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c6_reads_exe_lock_and_user_testbed(bench, plugins, monkeypatch, tmp_path):
    """讀使用者的 testbed：``SW_STAGE3_TESTBED`` 只讀該檔；沒設時同目錄的 ``testbed.yaml`` 優先於 example。"""
    locks = []
    monkeypatch.setattr(realhw_preflight, "bench_lock_path", lambda cfg=None, **_k: Path(cfg["bench_lock_path"]))
    monkeypatch.setattr(realhw_preflight, "acquire_benchlock",
                        lambda path: locks.append(Path(path).name) or os.open(os.devnull, os.O_RDONLY))
    case_id = _one_case(monkeypatch, lambda ctx: harness.CaseResult("PASS"))

    def alias(source, name):
        doc = _reliability_doc(bench, bench_lock_path=str(tmp_path / f"{name}.lock"))
        doc["testbed"]["devices"]["DUT"]["alias"] = name
        return l23._write_yaml(source, doc)

    plugin = _new_plugin(plugins, bench, "reliability")
    alias(bench.plugin_dir / "testbed.yaml.example", "from-example")
    alias(bench.plugin_dir / "testbed.yaml", "from-user")
    report, _md = _drive(plugin, bench, [case_id])
    assert [board["alias"] for board in report["meta"]["boards"]] == ["from-user"]

    monkeypatch.setenv(l23.TESTBED_ENV, str(alias(tmp_path / "side" / "bed.yaml", "from-env")))
    plugin = plugins["serialwrap_reliability"].Plugin()
    plugin.plugin_root = bench.plugin_dir
    report, _md = _drive(plugin, bench, [case_id])
    assert [board["alias"] for board in report["meta"]["boards"]] == ["from-env"]
    assert locks == ["from-user.lock", "from-env.lock"]
    used = {call["argv"][0] for call in bench.procs.calls if "daemon" in call["argv"]}
    assert used == {os.path.realpath(bench.cli)}


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("endpoint, prefixed", [(None, False), (ENDPOINT, True), ("unix://" + ENDPOINT, True)])
def test_c6_minicom_frontends_follow_the_endpoint(tmp_path, monkeypatch, endpoint, prefixed):
    """三處 ``serialwrap-minicom`` 都要連到本側 socket，而且不得自行另起 daemon；沒有端點時命令不變。"""
    from serialwrap_regression.cases import f05_console_coexist as f5

    commands = []

    class Tmux:
        def name(self, tag):
            return tag

        def new(self, session, command):
            commands.append(command)

        def kill(self, session):
            return None

    monkeypatch.setattr("time.sleep", lambda _s: None)
    monkeypatch.setenv("HOME", str(tmp_path))
    cfg = {"human_frontend": "tmux", "serialwrap_exe": "/opt/x/bin/serialwrap"}
    if endpoint:
        cfg["endpoint"] = endpoint
    sw = SimpleNamespace(run=lambda *a, **k: {"ok": True, "consoles": []})
    ctx = SimpleNamespace(cfg=cfg, tmux=Tmux(), sw=sw, note=lambda name, text: name)
    frontends.make_frontend_factory(cfg, tmux=ctx.tmux, sw=sw, os_name="posix")("t", "minicom").open("COM0")
    p0.p0_blog_clean(ctx)
    f5._stale_arm(ctx, "COM0", reboot=False, boot_wait_s=1.0)

    assert len(commands) == 3
    if not prefixed:
        assert commands == ["serialwrap-minicom COM0"] * 3
        return
    for command in commands:
        assert command.endswith("serialwrap-minicom COM0")
        assert f"SERIALWRAP_SOCKET={ENDPOINT}" in command
        assert "SERIALWRAP_AUTO_START_DAEMON=0" in command
        assert "SERIALWRAP_BIN=/opt/x/bin/serialwrap" in command


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c6_minicom_refuses_an_endpoint_it_cannot_reach():
    """``tcp://`` 端點沒有本機 socket 可給 ``serialwrap-minicom``：明確失敗，不得退回預設 socket。"""
    started = []
    tmux = SimpleNamespace(name=lambda tag: tag, new=lambda *a: started.append(a), kill=lambda _s: None)
    cfg = {"human_frontend": "tmux", "endpoint": "tcp://127.0.0.1:48700"}
    human = frontends.make_frontend_factory(cfg, tmux=tmux, sw=None, os_name="posix")("t", "minicom")
    with pytest.raises(frontends.FrontendError):
        human.open("COM0")
    assert started == []


# ---------------------------------------------------------------- C8：受測物身分

PRODUCERS = ("realhw", "regression", "reliability")
REG_CASE = "f1-limits-queryable"


def _run_producer(producer, bench, plugins, monkeypatch, **cfg):
    """跑一輪；回傳 (meta 或 None, report.md 或空字串, 拒跑訊息或 None, 案例是否執行)。"""
    entered = []
    monkeypatch.chdir(REPO_ROOT)
    if producer == "realhw":
        run = l23._run_realhw(bench, monkeypatch, ["--only", "p0-selftest"], cfg=cfg)
        report = run.report()
        text = (run.report_dir / "report.md").read_text(encoding="utf-8")
        refused = "；".join(report["meta"]["preflight_notes"]) if run.rc == 2 else None
        return report["meta"], text, refused, run.run_cases_calls > 0
    if producer == "reliability":
        case_id = _one_case(monkeypatch, lambda ctx: entered.append(1) or harness.CaseResult("PASS"))
    else:
        case_id = REG_CASE
        from serialwrap_regression import core

        monkeypatch.setattr(core, "run_case_blackbox",
                            lambda _id, _ctx: entered.append(1) or harness.CaseResult("PASS"))
    plugin = _new_plugin(plugins, bench, producer, **cfg)
    try:
        report, text = _drive(plugin, bench, [case_id])
    except RuntimeError as exc:
        assert type(exc).__name__ == "PreflightRefused", exc
        before = len(bench.procs.calls)
        plugin.teardown({"id": case_id}, None)
        assert len(bench.procs.calls) == before, "拒跑後的收尾不得再碰 daemon"
        return None, "", str(exc), bool(entered)
    return report["meta"], text, None, bool(entered)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("producer", PRODUCERS)
def test_c8_report_names_the_daemon_under_test(bench, plugins, monkeypatch, producer):
    """沒指定候選也要把實作、版本、程式碼指紋寫進 report.json 與 report.md。"""
    meta, text, refused, entered = _run_producer(producer, bench, plugins, monkeypatch)
    assert refused is None and entered
    subject = meta["subject"]
    assert (subject["implementation"], subject["version"], subject["code_fingerprint"]) == (
        "rust", l23.DAEMON_VERSION, FINGERPRINT)
    for value in ("rust", l23.DAEMON_VERSION, FINGERPRINT):
        assert value in text.split("| case |")[0]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("producer", PRODUCERS)
def test_c8_unknown_implementation_is_written_as_unknown(bench, plugins, monkeypatch, producer):
    """量不出是哪一種 daemon（不是安裝包啟動的）：照實寫 unknown 與原因，不猜。"""
    (bench.bundle / "release-manifest.json").unlink()
    meta, text, refused, _entered = _run_producer(producer, bench, plugins, monkeypatch)
    assert refused is None
    assert meta["subject"]["implementation"] == "unknown" and meta["subject"]["reason"]
    assert "unknown" in text.split("| case |")[0]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("producer", PRODUCERS)
def test_c8_matching_candidate_runs(bench, plugins, monkeypatch, producer):
    candidate = _copy_bundle(bench.bundle, bench.root / "candidate")
    _meta, _text, refused, entered = _run_producer(producer, bench, plugins, monkeypatch,
                                                   candidate_bundle=str(candidate))
    assert refused is None and entered


def _other_version(bench, candidate):
    _rust_manifest(candidate, version="0.5.9")


def _other_fingerprint(bench, candidate):
    _rust_manifest(candidate, code_fingerprint="0" * 12)


def _other_implementation(bench, candidate):
    _rust_manifest(candidate, implementation="python")


def _other_binary(bench, candidate):
    doc = json.loads((candidate / "release-manifest.json").read_text(encoding="utf-8"))
    doc["components"]["daemon"]["launcher"]["sha256"] = "e" * 64
    (candidate / "release-manifest.json").write_text(json.dumps(doc), encoding="utf-8")


def _daemon_older_than_candidate(bench, candidate):
    _status(bench, code_fingerprint="1" * 12)


def _daemon_without_fingerprint(bench, candidate):
    _status(bench, code_fingerprint=None)


def _daemon_not_measurable(bench, candidate):
    bench.unavailable_pids.add(l23.START_PID)


def _candidate_unreadable(bench, candidate):
    (candidate / "release-manifest.json").unlink()


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("producer", PRODUCERS)
@pytest.mark.parametrize("change", [_other_version, _other_fingerprint, _other_implementation, _other_binary,
                                    _daemon_older_than_candidate, _daemon_without_fingerprint,
                                    _daemon_not_measurable, _candidate_unreadable], ids=lambda fn: fn.__name__[1:])
def test_c8_mismatch_refuses_the_whole_run(bench, plugins, monkeypatch, producer, change):
    """與指定候選有任何一項不同、或任一邊量不到：整場拒跑，一支案例都不執行，bench 鎖要放掉。"""
    candidate = _copy_bundle(bench.bundle, bench.root / "candidate")
    change(bench, candidate)
    _meta, _text, refused, entered = _run_producer(producer, bench, plugins, monkeypatch,
                                                   candidate_bundle=str(candidate))
    assert refused is not None and "候選" in refused
    assert not entered
    for fd in bench.bench_fds:
        with pytest.raises(OSError):
            os.fstat(fd)


# ---------------------------------------------------------------- C7：rm-topo 五支

TOPOLOGIES = ("rm_topo_direct", "rm_topo_nat_host", "rm_topo_dual_nat", "rm_topo_agent_pull", "rm_topo_gwports")


def _topology(monkeypatch, tmp_path, name, cfg, *, rc=0, stdout="OK\n"):
    """跑一支 rm-topo；回傳 (結果, 交給 bash 的環境變數或 None)。"""
    envs = []

    def run(argv, *args, **kwargs):
        if argv[0] == "bash":
            envs.append(dict(kwargs["env"]))
            return SimpleNamespace(returncode=rc, stdout=stdout, stderr="")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    monkeypatch.setattr(remote.subprocess, "run", run)
    monkeypatch.delenv("SW_STAGE3_RESOURCE_TAG", raising=False)
    ctx = harness.Ctx(cfg=cfg, report_dir=tmp_path / "rep", case_dir=tmp_path / "rep" / name, sw=None, tmux=None,
                      usbipd=None, systemd=None)
    return getattr(remote, name)(ctx), (envs[0] if envs else None)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("name", TOPOLOGIES)
def test_c7_topology_uses_the_candidate_bundle(tmp_path, monkeypatch, name):
    """CLI 與 daemon 都掛載候選安裝包；候選取 ``candidate_bundle``，沒設時取 ``serialwrap_exe`` 所在的安裝。"""
    bundle, cli, _launcher = l23._make_install(tmp_path / "inst")
    _rust_manifest(bundle)
    monkeypatch.setenv("SERIALWRAP_CLI_BUNDLE_DIR", "/somewhere/else")
    for cfg in ({"serialwrap_exe": str(cli)},
                {"serialwrap_exe": "/nonexistent/serialwrap", "candidate_bundle": str(bundle)}):
        result, env = _topology(monkeypatch, tmp_path, name, cfg)
        assert result.verdict == "PASS", result
        assert os.path.realpath(env["SERIALWRAP_CLI_BUNDLE_DIR"]) == os.path.realpath(bundle)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("name", TOPOLOGIES)
@pytest.mark.parametrize("problem", ["python", "tampered", "no_candidate"])
def test_c7_wrong_candidate_fails_before_docker(tmp_path, monkeypatch, name, problem):
    """候選的 daemon 不是 Rust、執行檔與 manifest 不符、或根本沒有候選：FAIL，不啟動容器。"""
    bundle, cli, launcher = l23._make_install(tmp_path / "inst")
    _rust_manifest(bundle, **({"implementation": "python"} if problem == "python" else {}))
    if problem == "tampered":
        launcher.write_bytes(b"other daemon\n")
    cfg = {"serialwrap_exe": "serialwrap" if problem == "no_candidate" else str(cli)}
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    result, env = _topology(monkeypatch, tmp_path, name, cfg)
    assert result.verdict == "FAIL" and "候選" in result.reason, result
    assert env is None


_FAKE_DOCKER = r'''#!/bin/sh
printf '%s\n' "$*" >>"$FAKE_DOCKER_LOG"
case "$*" in
  *"test -f "*"/sw-uart.env"*) exit 0 ;;
  *"cat "*"/sw-uart.env"*) echo "export SERIALWRAP_RUN_DIR=/tmp/run" ;;
  *"daemon status"*) printf '%s\n' "$FAKE_STATUS" ;;
  *"readlink"*"/exe"*) printf '%s\n' "$FAKE_IMAGE" ;;
  *"base64 -w0 /proc/"*"/cmdline"*) printf '%s' "$FAKE_CMDLINE_B64" ;;
  *"sha256sum -- *"*) printf '%s  func-test.yaml\n' "$FAKE_PROFILE_SHA256" ;;
  *"sha256sum"*) printf '%s  -\n' "$FAKE_SHA256" ;;
esac
exit 0
'''


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("wrong", ["none", "image", "version", "fingerprint", "sha256"])
def test_c7_container_daemon_is_checked_before_the_first_assertion(tmp_path, wrong):
    """容器裡真正在跑的 daemon 必須是候選包那一支：映像、版本、指紋、內容任一不符，第一個拓樸斷言之前就 FAIL。"""
    bundle, cli, launcher = l23._make_install(tmp_path / "inst")
    _rust_manifest(bundle)
    # V053-5d631ff-2：每個拓樸另量測 profiles——候選包自帶出貨 profiles，daemon 命令列帶 --profile-dir。
    shipped = bundle / "py" / "sw_core" / "assets" / "profiles"
    shipped.mkdir(parents=True)
    (shipped / "default.yaml").write_text("defaults: {}\nprofiles: {}\n", encoding="utf-8")
    # V053-87074e6-1：候選必須宣告出貨 profiles 樹摘要，量測才會被接受。
    from sw_core import release_manifest as sw_manifest

    manifest_path = bundle / "release-manifest.json"
    doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    doc["components"]["assets"] = {"profiles_sha256": sw_manifest.tree_sha256(str(shipped))}
    manifest_path.write_text(json.dumps(doc), encoding="utf-8")
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    docker = fake_bin / "docker"
    docker.write_text(_FAKE_DOCKER, encoding="utf-8")
    docker.chmod(0o755)
    log = tmp_path / "docker.log"
    captured = {}

    # 取得 rm-topo 真正交給腳本的環境，再用它跑真的腳本（docker 是假的）。
    with pytest.MonkeyPatch.context() as patch:
        result, env = _topology(patch, tmp_path, "rm_topo_direct", {"serialwrap_exe": str(cli)})
        captured.update(env or {})
    assert result.verdict == "PASS"
    status = {"ok": True, "pid": 77, "version": "0.0.1" if wrong == "version" else l23.DAEMON_VERSION,
              "code_fingerprint": "0" * 12 if wrong == "fingerprint" else FINGERPRINT}
    captured.update(
        PATH=f"{fake_bin}:{os.environ['PATH']}", FAKE_DOCKER_LOG=str(log), FAKE_STATUS=json.dumps(status),
        FAKE_IMAGE="/usr/local/bin/python3.11" if wrong == "image" else "/opt/sw-bundle/bin/serialwrapd",
        FAKE_SHA256="0" * 64 if wrong == "sha256" else hashlib.sha256(launcher.read_bytes()).hexdigest(),
        FAKE_CMDLINE_B64=base64.b64encode(
            b"/opt/sw-bundle/bin/serialwrapd\x00--profile-dir\x00/tmp/sw-harness/config/profiles\x00").decode("ascii"),
        FAKE_PROFILE_SHA256="7" * 64)
    done = subprocess.run(["bash", str(remote._SCRIPT), "direct"], env=captured, capture_output=True, text=True,
                          timeout=60, check=False)
    calls = log.read_text(encoding="utf-8").splitlines()
    uart = next(line for line in calls if line.startswith("run ") and "uart_harness.py" in line)
    assert "SERIALWRAP_DAEMON_EXE=/opt/sw-bundle/bin/serialwrapd" in uart
    assert "SERIALWRAP_CLI_EXE=/opt/sw-bundle/bin/serialwrap" in uart
    reached = any(" remote status" in line for line in calls)
    if wrong == "none":
        assert reached, done.stderr
        return
    assert done.returncode != 0 and "候選" in done.stderr, done
    assert not reached
