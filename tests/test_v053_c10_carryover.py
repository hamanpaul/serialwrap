"""0.5.3 前段遺留與裁決 C10 測試：A 側宣告身分、f10-creds-fixed-then-ready C3／別名鍵、5b177e9-4、5b177e9-5。

依據：
- ``docs/rust-refactor/reviews/rulings/v053.md`` C10、C3；
- ``low-backlog-053.md`` 的 ``5b177e9-4``（刪除的私有 workdir 不得留壞路徑於理由）與 ``5b177e9-5``（重開前基準失敗時重試）。
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "tests"))
sys.path.insert(0, str(REPO_ROOT / "regression"))
sys.path.insert(0, str(REPO_ROOT / "reliability"))

import test_stage3_l23_producers as l23  # noqa: E402
from realhw import deployed_content, harness, reboot_proof, subject  # noqa: E402
from realhw.cases import remote  # noqa: E402
from serialwrap_regression.cases import f09_boot_uboot as f9  # noqa: E402
from serialwrap_regression.cases import f10_device_handoff as f10_handoff  # noqa: E402
from serialwrap_regression.cases import f10_login_creds as f10_login  # noqa: E402
from sw_core import release_manifest  # noqa: E402
from sw_core.auth import resolve_session_auth  # noqa: E402
from sw_core.config import load_profiles  # noqa: E402
from tools.stage3 import python_launcher  # noqa: E402

TOPOLOGIES = ("rm_topo_direct", "rm_topo_nat_host", "rm_topo_dual_nat", "rm_topo_agent_pull", "rm_topo_gwports")
PY_VERSION = "0.5.2"
PY_FINGERPRINT = "a1b2c3d4e5f6"
RUST_FINGERPRINT = hashlib.sha256(b"pd-daemon\n").hexdigest()[:12]
_USER, _SECRET = "swreg-bcm-user-4D9A", "swreg-bcm-pass-8E2C"


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _make_python_bundle(root: Path, *, launcher_mode: bool = False) -> tuple[Path, Path, Path, Path]:
    """建一個 Stage 1/2 形狀的 Python 基線安裝包（支援舊直譯器複本與 v053 E3 啟動檔兩種模式）；回傳的 CLI 是該平台的安裝入口。

    Windows 的安裝入口在安裝根的 ``bin``，以 ``current-release.json`` 指向 ``versions/<V>``；少了它，
    ``deployed_content.install_dir`` 找不到安裝包，案例會以別的原因失敗。
    """
    entry_bin = root / "bin"
    if os.name == "nt":
        root = root / "versions" / "v1"
    (root / "bin").mkdir(parents=True, exist_ok=True)
    (root / "py" / "bin").mkdir(parents=True, exist_ok=True)
    cli = root / "bin" / ("serialwrap.exe" if os.name == "nt" else "serialwrap")
    launcher = root / "bin" / "serialwrapd"
    runtime = root / "py" / "bin" / "python3"
    script = root / "py" / "serialwrapd.py"

    cli.write_bytes(b"#!/bin/sh\necho serialwrap 0.5.2\n")
    launcher.write_bytes(b"#!/bin/sh\nexec \"$(dirname \"$0\")/../py/bin/python3\" -I -B \"$(dirname \"$0\")/../py/serialwrapd.py\"\n")
    if launcher_mode:
        launcher_src = REPO_ROOT / "scripts" / "rust" / "bundle-python3-launcher"
        runtime.write_bytes(launcher_src.read_bytes())
        assert _sha256_bytes(runtime.read_bytes()) == python_launcher.LAUNCHER_SHA256
    else:
        runtime.write_bytes(b"\x7fELF-fake-python-runtime\n")
    script.write_bytes(b"# fake python serialwrapd\n")
    for p in (cli, launcher, runtime):
        p.chmod(0o755)

    manifest = {
        "schema_version": 1,
        "bundle_version": PY_VERSION,
        "stage": "1",
        "components": {
            "cli": {"implementation": "rust", "version": PY_VERSION, "path": f"bin/{cli.name}", "sha256": _sha256_bytes(cli.read_bytes())},
            "daemon": {
                "implementation": "python",
                "version": PY_VERSION,
                "code_fingerprint": PY_FINGERPRINT,
                "launcher": {"path": "bin/serialwrapd", "sha256": _sha256_bytes(launcher.read_bytes())},
                "runtime": {"path": "py/bin/python3", "python_version": "3.12.3", "sha256": _sha256_bytes(runtime.read_bytes())},
                "entry": ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"],
            },
        },
        "pairing": {"rule": "exact", "cli_version": PY_VERSION, "daemon_version": PY_VERSION},
    }
    (root / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    if os.name == "nt":
        entry_bin.mkdir(parents=True)
        (entry_bin / cli.name).write_bytes(cli.read_bytes())
        (entry_bin / "current-release.json").write_text(json.dumps({"dir": "versions/v1"}), encoding="utf-8")
        cli = entry_bin / cli.name
    return root, cli, launcher, runtime


def _make_rust_bundle(root: Path) -> tuple[Path, Path, Path]:
    bundle, cli, launcher = l23._make_install(root)
    doc = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
    doc.update(stage="3", retirement={"python_daemon": "removed"}, bundle_version=l23.DAEMON_VERSION)
    doc["components"]["daemon"].update({
        "implementation": "rust",
        "version": l23.DAEMON_VERSION,
        "code_fingerprint": RUST_FINGERPRINT,
    })
    (bundle / "release-manifest.json").write_text(json.dumps(doc), encoding="utf-8")
    return bundle, cli, launcher


def _run_topo(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, name: str, cfg: dict[str, Any]) -> tuple[Any, dict[str, str] | None]:
    envs: list[dict[str, str]] = []

    def fake_run(argv: Any, *args: Any, **kwargs: Any) -> Any:
        if argv and argv[0] == "bash":
            envs.append(dict(kwargs["env"]))
            return SimpleNamespace(returncode=0, stdout="OK\n", stderr="")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    monkeypatch.setattr(remote.subprocess, "run", fake_run)
    monkeypatch.delenv("SW_STAGE3_RESOURCE_TAG", raising=False)
    ctx = harness.Ctx(
        cfg=cfg,
        report_dir=tmp_path / "rep",
        case_dir=tmp_path / "rep" / name,
        sw=None,
        tmux=None,
        usbipd=None,
        systemd=None,
    )
    return getattr(remote, name)(ctx), (envs[0] if envs else None)


# ---------------------------------------------------------------- C10：rm-topo 五支依宣告身分核對


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("name", TOPOLOGIES)
def test_c10_python_declared_allows_python_bundle_all_five_topologies(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str):
    """C10：A 側宣告為 Python 時，Python 候選包通過五支 rm-topo，並把宣告傳給容器腳本。"""
    bundle, cli, _launcher, _runtime = _make_python_bundle(tmp_path / "a-py")
    monkeypatch.setenv("SW_STAGE3_DAEMON_IMPLEMENTATION", "python")
    result, env = _run_topo(monkeypatch, tmp_path, name, {"serialwrap_exe": str(cli)})
    assert result.verdict == "PASS", result
    assert env is not None
    assert env["SERIALWRAP_EXPECTED_IMPLEMENTATION"] == "python"
    assert env["SERIALWRAP_BUNDLE_DAEMON"] == "1"
    assert os.path.realpath(env["SERIALWRAP_CLI_BUNDLE_DIR"]) == os.path.realpath(bundle)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("name", TOPOLOGIES)
def test_c10_python_declared_rejects_rust_bundle_all_five_topologies(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str):
    """C10：A 側宣告為 Python 但候選包是 Rust 時，五支 rm-topo 必須在進容器前失敗。"""
    _bundle, cli, _launcher = _make_rust_bundle(tmp_path / "b-rust")
    monkeypatch.setenv("SW_STAGE3_DAEMON_IMPLEMENTATION", "python")
    result, env = _run_topo(monkeypatch, tmp_path, name, {"serialwrap_exe": str(cli)})
    assert (result.verdict, result.reason_code) == ("FAIL", "candidate_unusable"), result
    assert "不是宣告的 python" in result.reason
    assert env is None


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("bad_env, bad_cfg", [
    ("unknown", None),
    ("go", None),
    ("python", "rust"),
], ids=["unknown", "invalid", "conflict"])
def test_c10_invalid_or_conflicting_declaration_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, bad_env: str, bad_cfg: str | None
):
    """C10：即使候選包是合法 Rust，無效或互相矛盾的受測實作宣告仍一律 fail-closed，不得進容器。"""
    _bundle, cli, _launcher = _make_rust_bundle(tmp_path / "b-rust")
    monkeypatch.setenv("SW_STAGE3_DAEMON_IMPLEMENTATION", bad_env)
    cfg: dict[str, Any] = {"serialwrap_exe": str(cli)}
    if bad_cfg is not None:
        cfg["expected_implementation"] = bad_cfg
    result, env = _run_topo(monkeypatch, tmp_path, "rm_topo_direct", cfg)
    assert (result.verdict, result.reason_code) == ("FAIL", "candidate_unusable"), result
    assert env is None


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c10_python_tampered_runtime_fails_before_docker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """C10：Python 候選包的 runtime 檔案被竄改時，進容器前就拒跑。"""
    _bundle, cli, _launcher, runtime = _make_python_bundle(tmp_path / "a-py")
    runtime.write_bytes(b"tampered-runtime\n")
    monkeypatch.setenv("SW_STAGE3_DAEMON_IMPLEMENTATION", "python")
    result, env = _run_topo(monkeypatch, tmp_path, "rm_topo_direct", {"serialwrap_exe": str(cli)})
    assert (result.verdict, result.reason_code) == ("FAIL", "candidate_unusable"), result
    assert "runtime 與它的 release manifest 不符" in result.reason
    assert env is None


# ---------------------------------------------------------------- C8：以啟動檔啟動的 Python daemon 與候選比對


_STATUS = {"pid": 4242, "version": PY_VERSION, "code_fingerprint": PY_FINGERPRINT}


def _inspect(monkeypatch: pytest.MonkeyPatch, install: tuple[Path, Path, Path, Path], candidate: Path,
             image: Path | str, image_sha256: str) -> tuple[dict[str, Any], list[str]]:
    """以合成的 live 量測跑 ``subject.inspect``；argv 一律是 ``install`` 自己的 daemon 進入點。"""
    bundle, cli, _launcher, runtime = install
    row = {"pid": 4242, "image_path": os.path.realpath(image), "image_sha256": image_sha256,
           "argv": [str(runtime), "-I", "-B", str(bundle / "py" / "serialwrapd.py")],
           "in_install": Path(os.path.realpath(image)).is_relative_to(os.path.realpath(bundle)), "error": None}
    monkeypatch.setattr(deployed_content, "live_daemon", lambda pid, root, **_kw: row)
    identity, refusals, _live = subject.inspect({"candidate_bundle": str(candidate)}, str(cli), dict(_STATUS))
    return identity, refusals


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c8_launcher_mode_python_daemon_matches_its_candidate(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """啟動檔模式的 image 是主機直譯器，雜湊不可能等於 bundle 內的啟動檔；身分相符就不得拒跑。"""
    install = _make_python_bundle(tmp_path / "inst", launcher_mode=True)
    candidate = _make_python_bundle(tmp_path / "cand", launcher_mode=True)[0]
    identity, refusals = _inspect(monkeypatch, install, candidate, python_launcher.LAUNCHER_INTERPRETER, "2" * 64)
    assert refusals == []
    assert identity["implementation"] == "python"
    assert identity["image_sha256"] == "2" * 64
    assert identity["runtime_sha256"] == python_launcher.LAUNCHER_SHA256


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c8_launcher_mode_tampered_launcher_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """啟動檔被改過（manifest 沒變）時，比的是檔案實際的位元組，必須拒跑。"""
    install = _make_python_bundle(tmp_path / "inst", launcher_mode=True)
    candidate = _make_python_bundle(tmp_path / "cand", launcher_mode=True)[0]
    install[3].write_bytes(b"#!/bin/bash\nexec /tmp/other-python \"$@\"\n")
    _identity, refusals = _inspect(monkeypatch, install, candidate, python_launcher.LAUNCHER_INTERPRETER, "2" * 64)
    assert len(refusals) == 1 and "執行檔雜湊" in refusals[0], refusals


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c8_launcher_mode_missing_launcher_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """啟動檔讀不到就是量不到，不得退回比主機直譯器。"""
    install = _make_python_bundle(tmp_path / "inst", launcher_mode=True)
    candidate = _make_python_bundle(tmp_path / "cand", launcher_mode=True)[0]
    install[3].unlink()
    _identity, refusals = _inspect(monkeypatch, install, candidate, python_launcher.LAUNCHER_INTERPRETER,
                                   python_launcher.LAUNCHER_SHA256)
    assert len(refusals) == 1 and "執行檔雜湊 候選為" in refusals[0] and "受測為 unknown" in refusals[0], refusals


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c8_launcher_daemon_never_matches_a_copy_runtime_candidate(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """候選是 0.5.2 形狀（直譯器複本）時，主機直譯器即使位元組相同，也不是候選那個安裝包的 daemon。"""
    install = _make_python_bundle(tmp_path / "inst", launcher_mode=True)
    candidate = _make_python_bundle(tmp_path / "cand")
    same_as_copy = _sha256_bytes(candidate[3].read_bytes())
    _identity, refusals = _inspect(monkeypatch, install, candidate[0], python_launcher.LAUNCHER_INTERPRETER,
                                   same_as_copy)
    assert len(refusals) == 1 and "執行檔雜湊" in refusals[0], refusals


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("same_runtime", [True, False], ids=["same", "different"])
def test_c8_copy_runtime_python_daemon_still_compares_the_image(tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
                                                                same_runtime: bool):
    """直譯器複本的安裝照舊比 image 雜湊，也不多出 ``runtime_sha256``。"""
    install = _make_python_bundle(tmp_path / "inst")
    candidate, _cli, _launcher, runtime = _make_python_bundle(tmp_path / "cand")
    if not same_runtime:
        document = json.loads((candidate / "release-manifest.json").read_text(encoding="utf-8"))
        document["components"]["daemon"]["runtime"]["sha256"] = "4" * 64
        (candidate / "release-manifest.json").write_text(json.dumps(document), encoding="utf-8")
    identity, refusals = _inspect(monkeypatch, install, candidate, install[3],
                                  _sha256_bytes(install[3].read_bytes()))
    assert "runtime_sha256" not in identity
    assert bool(refusals) is not same_runtime, refusals


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("side_label, expected_impl", [("A", "python"), ("B", "rust")])
def test_c10_l3_adapter_forwards_declared_implementation(tmp_path: Path, side_label: str, expected_impl: str):
    """Stage 3 L3 adapter 執行 realhw 時，依本側 manifest 宣告把 SW_STAGE3_DAEMON_IMPLEMENTATION 傳進子行程 env。"""
    import fakes_suites as fs
    import fakes_suites_l23 as f23
    from tools.stage3.suites import l3_realhw

    assert l3_realhw.DAEMON_IMPLEMENTATION_ENV == "SW_STAGE3_DAEMON_IMPLEMENTATION"
    with f23.registered():
        env = fs.ab_env(tmp_path / side_label, layer="l3", case_ids=["p0-doctor"])
        env.run(side_label)
        calls = env.runner.engine_calls()
    assert len(calls) == 1
    assert calls[0]["env"].get("SW_STAGE3_DAEMON_IMPLEMENTATION") == expected_impl


_FAKE_DOCKER_C10 = r'''#!/bin/sh
printf '%s\n' "$*" >>"$FAKE_DOCKER_LOG"
case "$*" in
  *"test -f "*"/sw-uart.env"*) exit 0 ;;
  *"cat "*"/sw-uart.env"*) echo "export SERIALWRAP_RUN_DIR=/tmp/run" ;;
  *"daemon status"*) printf '%s\n' "$FAKE_STATUS" ;;
  *"readlink"*"/exe"*) printf '%s\n' "$FAKE_IMAGE" ;;
  *"sha256sum -- "*) [ -n "$FAKE_PROFILE_LISTING" ] || exit 1; printf '%s\n' "$FAKE_PROFILE_LISTING" ;;
  *"sha256sum"*) printf '%s  -\n' "$FAKE_SHA256" ;;
  *"base64"*"/cmdline"*) printf '%s' "$FAKE_CMDLINE_B64" ;;
esac
exit 0
'''


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "scenario",
    [
        "ok_copy", "ok_launcher", "wrong_rust_image", "wrong_script_argv", "missing_cmdline", "wrong_version", "wrong_sha",
        "no_profile_dir", "no_effective_profile",
    ],
)
def test_c10_remote_tunnel_script_verifies_python_container_daemon(tmp_path: Path, scenario: str):
    """C10：remote_tunnel_test.sh 在宣告 Python 時用共用分類器驗證容器 daemon，實際是 Rust 或未知一律於首斷言前 FAIL。

    身分相符之後還要量 profiles（V053-5d631ff-2）：daemon 命令列沒有 ``--profile-dir``、或該目錄沒有測試 profile 時一樣
    在首斷言前 FAIL。
    """
    launcher_mode = scenario == "ok_launcher"
    bundle, cli, launcher, runtime = _make_python_bundle(tmp_path / "inst-py", launcher_mode=launcher_mode)
    shipped = bundle / "py" / "sw_core" / "assets" / "profiles"
    shipped.mkdir(parents=True)
    (shipped / "default.yaml").write_text("defaults: {}\nprofiles: {}\n", encoding="utf-8")
    document = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
    document["components"]["assets"] = {"profiles_sha256": release_manifest.tree_sha256(str(shipped))}
    (bundle / "release-manifest.json").write_text(json.dumps(document), encoding="utf-8")
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    docker = fake_bin / "docker"
    docker.write_text(_FAKE_DOCKER_C10, encoding="utf-8")
    docker.chmod(0o755)
    log = tmp_path / "docker.log"

    captured: dict[str, str] = {}
    with pytest.MonkeyPatch.context() as patch:
        patch.setenv("SW_STAGE3_DAEMON_IMPLEMENTATION", "python")
        result, env = _run_topo(patch, tmp_path, "rm_topo_direct", {"serialwrap_exe": str(cli)})
        captured.update(env or {})
    assert result.verdict == "PASS", result

    status = {
        "ok": True,
        "pid": 88,
        "version": "0.9.9" if scenario == "wrong_version" else PY_VERSION,
        "code_fingerprint": PY_FINGERPRINT,
    }
    bare_cmdline = b"/opt/sw-bundle/py/bin/python3\x00-I\x00-B\x00/opt/sw-bundle/py/serialwrapd.py\x00"
    good_cmdline = bare_cmdline + b"--profile-dir\x00/tmp/run/profiles\x00"
    if scenario == "ok_launcher":
        fake_image = python_launcher.interpreter_realpath()
        fake_sha = "1" * 64  # E3 啟動檔分支不比對主機直譯器 SHA
        cmdline_bytes = good_cmdline
    elif scenario == "wrong_rust_image":
        fake_image = "/opt/sw-bundle/bin/serialwrapd"
        fake_sha = _sha256_bytes(launcher.read_bytes())
        cmdline_bytes = b"/opt/sw-bundle/bin/serialwrapd\x00"
    elif scenario == "wrong_script_argv":
        fake_image = "/opt/sw-bundle/py/bin/python3"
        fake_sha = _sha256_bytes(runtime.read_bytes())
        cmdline_bytes = b"/opt/sw-bundle/py/bin/python3\x00-I\x00-B\x00/opt/foreign/serialwrapd.py\x00"
    elif scenario == "missing_cmdline":
        fake_image = "/opt/sw-bundle/py/bin/python3"
        fake_sha = _sha256_bytes(runtime.read_bytes())
        cmdline_bytes = b""
    else:
        fake_image = "/opt/sw-bundle/py/bin/python3"
        fake_sha = "0" * 64 if scenario == "wrong_sha" else _sha256_bytes(runtime.read_bytes())
        cmdline_bytes = bare_cmdline if scenario == "no_profile_dir" else good_cmdline

    captured.update(
        PATH=f"{fake_bin}:{os.environ['PATH']}",
        FAKE_DOCKER_LOG=str(log),
        FAKE_STATUS=json.dumps(status),
        FAKE_IMAGE=fake_image,
        FAKE_SHA256=fake_sha,
        FAKE_CMDLINE_B64=base64.b64encode(cmdline_bytes).decode("ascii") if cmdline_bytes else "",
        FAKE_PROFILE_LISTING="" if scenario == "no_effective_profile" else f"{'c' * 64}  func-test.yaml",
    )
    done = subprocess.run(
        ["bash", str(remote._SCRIPT), "direct"],
        env=captured,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    calls = log.read_text(encoding="utf-8").splitlines()
    reached = any(" remote status" in line for line in calls)
    if scenario in ("ok_copy", "ok_launcher"):
        assert reached, done.stderr
        return
    assert done.returncode != 0 and "候選" in done.stderr, done
    assert not reached


# ---------------------------------------------------------------- C3 + 別名鍵：f10-creds-fixed-then-ready 與 5b177e9-4


def _b64_line(text: str) -> str:
    return base64.b64encode(f"{text}\n".encode()).decode()


def _leaks(root: Path, *texts: str) -> list[str]:
    needles = [_SECRET, _USER, _b64_line(_SECRET), _b64_line(_USER)]
    found = [
        str(path)
        for path in root.rglob("*")
        if path.is_file() and any(needle in path.read_text(encoding="utf-8", errors="replace") for needle in needles)
    ]
    return found + [text for text in texts if any(needle in text for needle in needles)]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "template, source",
    [
        ({"user_env": "U_KEY", "pass_env": "P_KEY"}, "env_file"),
        ({"username_env": "U_KEY", "password_env": "P_KEY"}, "env_file"),
        ({"login_env": "U_KEY", "pw_env": "P_KEY"}, "env_file"),
        ({"username_env": "U_KEY", "password_env": "P_KEY"}, "environ"),
        ({"login_env": "U_KEY", "pw_env": "P_KEY"}, "environ"),
        ({"username": _USER, "pw_env": "P_KEY"}, "env_file"),
        ({"username": _USER, "password_env": "P_KEY"}, "environ"),
    ],
    ids=["canonical-file", "username_env-file", "login_env-file", "username_env-env", "login_env-env", "literal-pw-file", "literal-password-env"],
)
def test_resolve_prod_bcm_credentials_recognizes_alias_keys(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, template: dict[str, Any], source: str
):
    """_resolve_prod_bcm_credentials 須認得 daemon 接受的全部別名鍵與字面 username。"""
    monkeypatch.delenv("U_KEY", raising=False)
    monkeypatch.delenv("P_KEY", raising=False)
    tpl = dict(template)
    if source == "env_file":
        env_path = tmp_path / "bcm.env"
        env_path.write_text(f"U_KEY={_USER}\nP_KEY={_SECRET}\n", encoding="utf-8")
        tpl["env_file"] = "bcm.env"
    else:
        monkeypatch.setenv("U_KEY", _USER)
        monkeypatch.setenv("P_KEY", _SECRET)

    assert f10_login._resolve_prod_bcm_credentials(tpl, tmp_path) == (_USER, _SECRET)


class _FakeLoginThrowaway:
    """模擬 ThrowawayDaemon：把帳密寫入 WAL 與 daemon.log，並驗證 sandbox profile 確實解析得出真帳密。"""

    seen: list["_FakeLoginThrowaway"] = []
    start_fails = False
    ready_state = "READY"

    def __init__(self, exe: str, workdir: Path, by_id_dir: Path, profile_yaml: str) -> None:
        self.workdir = Path(workdir)
        self.profile = yaml.safe_load(profile_yaml)
        self.mode: int | None = None
        self.env_file_path: Path | None = None
        self.resolved_auth: tuple[str | None, str | None] = (None, None)
        type(self).seen.append(self)

    def __enter__(self) -> "_FakeLoginThrowaway":
        for sub in ("wal", "profiles"):
            (self.workdir / sub).mkdir(parents=True, exist_ok=True)
        if os.name == "posix":
            self.mode = self.workdir.stat().st_mode & 0o077
        (self.workdir / "wal" / "raw.wal.ndjson").write_text(
            "".join(
                f'{{"seq":{seq},"dir":"TX","payload_b64":"{_b64_line(text)}"}}\n'
                for seq, text in enumerate((_USER, _SECRET), start=1)
            ),
            encoding="utf-8",
        )
        (self.workdir / "daemon.log").write_text(f"login {_USER} {_SECRET}\n", encoding="utf-8")
        tpl_name, tpl = next(iter(self.profile["profiles"].items()))
        if tpl.get("env_file"):
            self.env_file_path = Path(tpl["env_file"])
        # 用真實 sw_core 規則檢查 sandbox profile + creds.env 是否真能解出帳密。
        target = {"act_no": 1, "com": "COM0", "profile": tpl_name, "device_by_id": "/dev/serial/by-id/usb-S1"}
        (self.workdir / "profiles" / "default.yaml").write_text(
            yaml.safe_dump({**self.profile, "targets": [target]}), encoding="utf-8"
        )
        auth, _res = resolve_session_auth(load_profiles(str(self.workdir / "profiles")).profiles[0])
        self.resolved_auth = (auth.username, auth.password)
        if type(self).start_fails:
            raise RuntimeError(f"throwaway daemon 未在 20s 內就緒（log：{self.workdir}/daemon.log）")
        return self

    def __exit__(self, *_exc: Any) -> None:
        return None

    def run(self, *args: str, **_kw: Any) -> dict[str, Any]:
        if args[:2] == ("session", "list"):
            return {"ok": True, "sessions": [{"com": "COM0", "device_by_id": "/dev/serial/by-id/usb-S1", "state": type(self).ready_state}]}
        return {"ok": True}

    def wal_text(self) -> str:
        return (self.workdir / "wal" / "raw.wal.ndjson").read_text(encoding="utf-8")


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("outcome", ["ready", "not_ready", "start_failed", "raised"])
@pytest.mark.parametrize(
    "declared",
    [
        {"user_env": "BCM_U", "pass_env": "BCM_P"},
        {"username_env": "BCM_U", "password_env": "BCM_P"},
        {"login_env": "BCM_U", "pw_env": "BCM_P"},
        {"username": _USER, "pw_env": "BCM_P"},
    ],
    ids=["canonical", "username_env", "login_env", "literal_user"],
)
def test_c3_f10_creds_fixed_then_ready_keeps_workdir_and_creds_out_of_report(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, outcome: str, declared: dict[str, Any]
):
    """C3＋別名鍵＋5b177e9-4：f10-creds-fixed-then-ready 的 workdir 與 creds.env 一律在報告目錄外、用完即刪、零帳密外流。"""
    profile_dir = tmp_path / "profiles"
    profile_dir.mkdir()
    (profile_dir / "bcm.env").write_text(f"BCM_U={_USER}\nBCM_P={_SECRET}\n", encoding="utf-8")
    (profile_dir / "default.yaml").write_text(
        yaml.safe_dump({"profiles": {"bcm": {"platform": "bcm", "env_file": "bcm.env", **declared}}}),
        encoding="utf-8",
    )
    monkeypatch.setenv("SERIALWRAP_PROFILE_DIR", str(profile_dir))
    monkeypatch.setattr(f10_login, "_sandbox_symlink_for_board", lambda board, by_id_dir: "usb-S1")
    monkeypatch.setattr(f10_login, "_reclaim_and_ensure_ready", lambda ctx, com: None)
    monkeypatch.setattr(f10_login, "_wait_dynamic_sessions", lambda ta, **k: ta.run("session", "list"))
    if outcome == "raised":
        monkeypatch.setattr(f10_login, "_wait_state", lambda *a, **k: (_ for _ in ()).throw(KeyError("boom")))
    else:
        monkeypatch.setattr(f10_login, "_wait_state", lambda ta, com, want, **k: ta.run("session", "list")["sessions"][0])

    _FakeLoginThrowaway.seen = []
    _FakeLoginThrowaway.start_fails = outcome == "start_failed"
    _FakeLoginThrowaway.ready_state = "READY" if outcome == "ready" else "ATTACHED"
    monkeypatch.setattr(f10_login.guards, "ThrowawayDaemon", _FakeLoginThrowaway)

    report = tmp_path / "report"
    case_dir = report / "f10-creds-fixed-then-ready"
    case_dir.mkdir(parents=True)

    def note(name: str, content: str) -> str:
        (case_dir / name).write_text(content, encoding="utf-8")
        return name

    ctx = SimpleNamespace(
        cfg={
            "serialwrap_exe": "/opt/x/serialwrap",
            "boards": [
                {"com": "COM0", "platform": "prpl", "serial": "S0"},
                {"com": "COM1", "platform": "bcm", "serial": "S1"},
            ],
            "timeouts": {"ready_wait_s": 1},
        },
        case_dir=case_dir,
        note=note,
        sw=SimpleNamespace(run=lambda *a, **k: {"ok": True}),
    )

    result = None
    reason_texts: list[str] = []
    if outcome == "raised":
        with pytest.raises(KeyError):
            f10_login.f10_creds_fixed_then_ready(ctx)
    else:
        result = f10_login.f10_creds_fixed_then_ready(ctx)
        reason_texts.append(result.reason)
    assert len(_FakeLoginThrowaway.seen) == 1
    ta = _FakeLoginThrowaway.seen[0]

    assert ta.resolved_auth == (_USER, _SECRET), "sandbox profile 與 creds.env 必須讓 daemon 正確解出帳密"
    assert report not in ta.workdir.parents, "throwaway workdir 不得落在報告目錄內"
    assert not ta.workdir.exists(), "私有 workdir 用完必須刪除"
    if ta.env_file_path is not None:
        assert report not in ta.env_file_path.parents, "creds.env 不得落在報告目錄內"
        assert not ta.env_file_path.exists(), "creds.env 用完必須刪除"
    if os.name == "posix":
        assert ta.mode == 0, "私有 workdir 必須為 0700"
    assert _leaks(report, *reason_texts) == [], "報告目錄與理由不得出現任何帳密或 base64"

    if outcome == "ready":
        assert result is not None and result.verdict == "PASS", result
    elif outcome == "not_ready":
        assert result is not None and (result.verdict, result.reason_code) == ("FAIL", "creds_fixed_still_not_ready")
    elif outcome == "start_failed":
        assert result is not None and (result.verdict, result.reason_code) == ("SKIP", "throwaway_start_failed")
        assert str(ta.workdir) not in result.reason, f"理由不得指向已刪除的私有目錄：{result.reason}"
        assert "未保留" in result.reason, result.reason


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_5b177e9_4_handoff_start_failed_reason_omits_deleted_daemon_log_path(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """5b177e9-4：f10_device_handoff 私有 workdir 刪除後，throwaway_start_failed 理由不得指向已刪除的 daemon.log 路徑。"""
    profile_dir = tmp_path / "profiles"
    profile_dir.mkdir()
    (profile_dir / "default.yaml").write_text(yaml.safe_dump({"profiles": {"p": {"platform": "prpl"}}}), encoding="utf-8")
    monkeypatch.setenv("SERIALWRAP_PROFILE_DIR", str(profile_dir))
    monkeypatch.setattr(f10_handoff, "_sandbox_symlink_for_board", lambda board, by_id_dir: "usb-S0")
    monkeypatch.setattr(f10_handoff, "_reclaim_and_ensure_ready", lambda ctx, com: None)
    monkeypatch.setattr(os, "geteuid", lambda: 1000, raising=False)

    seen_workdirs: list[Path] = []

    class _FailingTA:
        def __init__(self, exe: str, workdir: Path, by_id_dir: Path, profile_yaml: str) -> None:
            self.workdir = Path(workdir)
            seen_workdirs.append(self.workdir)

        def __enter__(self) -> "_FailingTA":
            raise RuntimeError(f"throwaway daemon 未在 20s 內就緒（log：{self.workdir}/daemon.log）")

        def __exit__(self, *_exc: Any) -> None:
            return None

    monkeypatch.setattr(f10_handoff.guards, "ThrowawayDaemon", _FailingTA)
    case_dir = tmp_path / "report" / "f10-x"
    case_dir.mkdir(parents=True)
    ctx = SimpleNamespace(
        cfg={"serialwrap_exe": "/opt/x/serialwrap", "boards": [{"com": "COM0", "platform": "prpl", "serial": "S0"}]},
        case_dir=case_dir,
        note=lambda name, content: name,
        sw=SimpleNamespace(run=lambda *a, **k: {"ok": True}),
    )

    result = f10_handoff._run_with_handoff(ctx, "f10-release-drain-receipt", lambda *a: harness.CaseResult("PASS"))
    assert (result.verdict, result.reason_code) == ("SKIP", "throwaway_start_failed")
    assert seen_workdirs and not seen_workdirs[0].exists()
    assert str(seen_workdirs[0]) not in result.reason
    assert "swreg-ta-work-" not in result.reason
    assert "未保留" in result.reason


# ---------------------------------------------------------------- 5b177e9-5：重開前基準失敗時至少重試一次


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_5b177e9_5_reboot_proof_take_retries_even_when_first_attempt_exceeds_baseline_window(
    monkeypatch: pytest.MonkeyPatch,
):
    """5b177e9-5：首次基準讀取因 console 雜訊／逾時耗掉整個 _BASELINE_S 視窗時，仍須重試一次。"""
    clock = SimpleNamespace(now=1000.0)
    monkeypatch.setattr(time, "monotonic", lambda: clock.now)
    monkeypatch.setattr(time, "sleep", lambda s: setattr(clock, "now", clock.now + float(s)))

    calls = {"n": 0}

    def flaky_read(_ctx: Any, _com: str) -> reboot_proof.Reading:
        calls["n"] += 1
        if calls["n"] == 1:
            clock.now += reboot_proof._BASELINE_S + 5.0  # 首次讀取耗超整個基準視窗
            return reboot_proof.Reading("", "", "cmd1:no_matching_answer")
        return reboot_proof.Reading("boot_id", "11111111-2222-3333-4444-555555555555", "cmd2")

    monkeypatch.setattr(reboot_proof, "read", flaky_read)
    ctx = SimpleNamespace(note=lambda name, content: name)

    proof = reboot_proof.RebootProof.take(ctx, "COM0")
    assert calls["n"] == 2, f"第一次失敗後必須重試一次，實際只讀了 {calls['n']} 次"
    assert isinstance(proof, reboot_proof.RebootProof), proof
    assert proof.before.value == "11111111-2222-3333-4444-555555555555"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_5b177e9_5_f9_reboot_stale_ready_retries_baseline_on_console_noise(monkeypatch: pytest.MonkeyPatch):
    """5b177e9-5：f9_reboot_stale_ready 首次基準被 console 雜訊夾斷標記行且耗時超過視窗時，重試一次成功後照常判定。"""
    clock = SimpleNamespace(now=1000.0)
    monkeypatch.setattr(time, "monotonic", lambda: clock.now)
    monkeypatch.setattr(time, "sleep", lambda s: setattr(clock, "now", clock.now + float(s)))

    old_id = "11111111-2222-3333-4444-555555555555"
    new_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
    seq = [
        ("slow_noise", reboot_proof.Reading("", "", "cmd1:no_matching_answer")),
        ("baseline", reboot_proof.Reading("boot_id", old_id, "cmd2")),
        ("quiet", reboot_proof.Reading("", "", "submit:AUTOBOOT_QUIET")),
        ("rebooted", reboot_proof.Reading("boot_id", new_id, "cmd4")),
    ]
    idx = {"i": 0}

    def fake_read(_ctx: Any, _com: str) -> reboot_proof.Reading:
        tag, reading = seq[idx["i"]]
        idx["i"] += 1
        if tag == "slow_noise":
            clock.now += reboot_proof._BASELINE_S + 5.0
        return reading

    monkeypatch.setattr(reboot_proof, "read", fake_read)
    monkeypatch.setattr(f9, "_wait_quiet_cleared", lambda *a, **k: (True, {"state": "READY"}))
    monkeypatch.setattr(f9.guards, "ensure_ready", lambda *a, **k: True)
    sw = SimpleNamespace(
        session=lambda _com: {"state": "READY"},
        submit_and_wait=lambda *_a, **_k: {"status": "done"},
    )
    ctx = SimpleNamespace(
        cfg={"boards": [{"com": "COM0"}], "timeouts": {"boot_wait_s": 60}},
        sw=sw,
        note=lambda name, content: name,
    )
    res = f9.f9_reboot_stale_ready(ctx)
    assert res.verdict == "PASS", res
    assert idx["i"] == 4
