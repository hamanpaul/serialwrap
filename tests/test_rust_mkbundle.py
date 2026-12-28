"""P3-T16：`scripts/rust/mkbundle.sh --dev --out` 產生的完整 dev bundle 結構與 manifest 契約。

- bundle 於第一個需要它的測試內惰性建立（同一模組內只建一次）；建立失敗以 AssertionError 呈現。
- manifest 位置：`<out>/versions/<VERSION>/release-manifest.json`（與 Rust／Python 的 bundle 根定位一致）。
- schema 與 golden 來自 P1（`contracts/release_manifest.schema.json`、`contracts/cli_help/_meta.json`），缺檔即失敗、不得跳過。
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from pathlib import Path

import pytest
from wait_limits import join_or_fail

REPO = Path(__file__).resolve().parents[1]
MKBUNDLE = REPO / "scripts" / "rust" / "mkbundle.sh"
SCHEMA = REPO / "contracts" / "release_manifest.schema.json"
META = REPO / "contracts" / "cli_help" / "_meta.json"
VERSION = (REPO / "VERSION").read_text(encoding="utf-8").strip()
LICENSE_LISTS = REPO / "packaging" / "third-party"
LICENSE_FILE = "THIRD-PARTY-LICENSES.txt"
COM0COM_FIXTURE = REPO / "crates" / "sw-cli" / "tests" / "fixtures" / "com0com-component" / "optional" / "com0com"


def _expected_python_version(version: str) -> str:
    """Python bundle 依版本字串附上同一份 sw_core 原始碼指紋。"""
    from sw_core.version import compute_code_fingerprint

    fingerprint = compute_code_fingerprint()
    suffix = f" (code {fingerprint})" if fingerprint else ""
    return f"serialwrap {version}{suffix}"

pytestmark = [
    pytest.mark.posix_only,
    pytest.mark.process_rpc,
]


def _require_cargo() -> None:
    if shutil.which("cargo") is None:
        if os.environ.get("SW_REQUIRE_CARGO") == "1":
            pytest.fail("SW_REQUIRE_CARGO=1 但找不到 cargo（證據不足，非 PASS）")
        pytest.skip("cargo 不存在（證據不足，非 PASS）")


class _LazyBundle:
    """模組內共用的 dev bundle；可選 Stage 2 或 `--delegate-sentinel` 扁平佈局。"""

    def __init__(self, root: Path, *, sentinel: bool = False, stage: str | None = None) -> None:
        self._root = root
        self._sentinel = sentinel
        self._stage = stage
        self._out: Path | None = None

    def out(self) -> Path:
        _require_cargo()
        if self._out is None:
            out = self._root / ("sentinel bundle" if self._sentinel else "dev bundle")
            args = [str(MKBUNDLE), "--dev"]
            if self._stage is not None:
                args += ["--stage", self._stage]
            if self._sentinel:
                args.append("--delegate-sentinel")
            args += ["--out", str(out)]
            res = subprocess.run(
                args,
                capture_output=True,
                text=True,
                timeout=900,
                cwd=str(REPO),
                check=False,
            )
            assert res.returncode == 0, (
                f"mkbundle.sh {' '.join(args[1:])} 失敗（rc={res.returncode}）：{res.stderr.strip()}"
            )
            self._out = out
        return self._out


@pytest.fixture(scope="module")
def bundle(tmp_path_factory) -> _LazyBundle:
    return _LazyBundle(tmp_path_factory.mktemp("mkbundle", numbered=False))


@pytest.fixture(scope="module")
def sentinel_bundle(tmp_path_factory) -> _LazyBundle:
    return _LazyBundle(tmp_path_factory.mktemp("mkbundle-sentinel", numbered=False), sentinel=True)


@pytest.fixture(scope="module")
def stage2_bundle(tmp_path_factory) -> _LazyBundle:
    return _LazyBundle(tmp_path_factory.mktemp("mkbundle-stage2", numbered=False), stage="2")


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _run_windows_bundle_helper(command: str, *args: str, pythonpath: Path | None = None) -> subprocess.CompletedProcess:
    env = os.environ.copy()
    if pythonpath is not None:
        inherited = env.get("PYTHONPATH")
        env["PYTHONPATH"] = os.pathsep.join(
            part for part in (str(pythonpath), inherited) if part
        )
    return subprocess.run(
        [sys.executable, str(REPO / "scripts/rust/mkbundle_windows.py"), command, *args],
        cwd=REPO,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def _required_com0com_files() -> tuple[str, ...]:
    path = REPO / "scripts" / "rust" / "extract_com0com.py"
    spec = importlib.util.spec_from_file_location("extract_com0com_for_tests", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.REQUIRED_FILES


def _com0com_digest(version_dir: Path) -> str:
    result = subprocess.run(
        [sys.executable, str(REPO / "scripts/rust/com0com_digest.py"), str(version_dir), "optional/com0com/"],
        cwd=REPO,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout.strip()


def _refresh_windows_stage2_validator_fixture(
    root: Path,
    daemon: bytes,
    cli: bytes,
    *,
    with_com0com: bool = False,
    copy_com0com_fixture: bool = True,
    populate_com0com_payload: bool = True,
) -> Path:
    version_dir = root / "versions" / VERSION
    version_bin = version_dir / "bin"
    root_bin = root / "bin"
    version_bin.mkdir(parents=True, exist_ok=True)
    root_bin.mkdir(parents=True, exist_ok=True)
    (version_bin / "serialwrapd.exe").write_bytes(daemon)
    (version_bin / "serialwrap.exe").write_bytes(cli)
    (version_bin / "serialwrap-share.exe").write_bytes(b"rust-share-fixture")
    shutil.copyfile(LICENSE_LISTS / "THIRD-PARTY-LICENSES-windows.txt", version_dir / LICENSE_FILE)
    shutil.copy2(version_bin / "serialwrapd.exe", root_bin / "serialwrapd.exe")
    shutil.copy2(version_bin / "serialwrap.exe", root_bin / "serialwrap.exe")
    (root_bin / "current-release.json").write_text(
        json.dumps({"bundle_version": VERSION, "dir": f"versions/{VERSION}"}),
        encoding="utf-8",
    )
    component_args: list[str] = []
    if with_com0com:
        component_dir = version_dir / "optional" / "com0com"
        if copy_com0com_fixture:
            shutil.copytree(COM0COM_FIXTURE, component_dir, dirs_exist_ok=True)
        if populate_com0com_payload:
            for name in _required_com0com_files():
                (component_dir / name).write_bytes(f"fixture-payload:{name}".encode("ascii"))
        helper = version_bin / "sw-com0com-helper.exe"
        helper.write_bytes(b"fixture-helper")
        component_args = ["--com0com-dir", str(component_dir), "--com0com-helper", str(helper)]
    fingerprint = _sha256(version_bin / "serialwrapd.exe")[:12]
    result = _run_windows_bundle_helper(
        "manifest",
        "--version-dir", str(version_dir),
        "--source-root", str(REPO),
        "--version", VERSION,
        "--git-revision", "0123456789abcdef0123456789abcdef01234567",
        "--contract-revision", "89abcdef0123456789abcdef0123456789abcdef",
        "--expected-fingerprint", fingerprint,
        "--stage", "2",
        *component_args,
        pythonpath=version_dir / "py",
    )
    assert result.returncode == 0, result.stderr
    return version_dir


def _make_windows_stage2_validator_fixture(
    root: Path, daemon: bytes, cli: bytes, *, with_com0com: bool = False
) -> None:
    py_dir = root / "versions" / VERSION / "py"
    py_dir.mkdir(parents=True)
    shutil.copytree(
        REPO / "sw_core",
        py_dir / "sw_core",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    (py_dir / "python.exe").write_bytes(b"embedded-python-fixture")
    (py_dir / "python312._pth").write_text(
        "python312.zip\n.\nLib\\site-packages\n", encoding="utf-8"
    )
    _refresh_windows_stage2_validator_fixture(root, daemon, cli, with_com0com=with_com0com)


def _validate_windows_stage2_bundle(root: Path, *, require_com0com: bool = False) -> subprocess.CompletedProcess:
    args = ["--bundle-root", str(root), "--source-root", str(REPO), "--version", VERSION]
    if require_com0com:
        args.append("--require-com0com")
    return _run_windows_bundle_helper(
        "validate",
        *args,
    )


def _manifest(out: Path) -> dict:
    mpath = out / "versions" / VERSION / "release-manifest.json"
    assert mpath.exists(), f"manifest 不存在：{mpath}"
    return json.loads(mpath.read_text(encoding="utf-8"))


def _meta_python_version() -> str:
    return json.loads(META.read_text(encoding="utf-8"))["python_version"]


def test_manifest_validates_against_p1_schema(bundle):
    assert SCHEMA.exists(), "P1 contracts 缺少：contracts/release_manifest.schema.json"
    import jsonschema

    out = bundle.out()
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    validator = jsonschema.validators.validator_for(schema)(schema)
    errors = sorted(validator.iter_errors(_manifest(out)), key=lambda e: list(e.absolute_path))
    assert not errors, "; ".join(f"{list(e.absolute_path)}: {e.message}" for e in errors)


def test_s1m241_manifest_fingerprint_matches_bundled_python(bundle):
    out = bundle.out()
    version_dir = _vdir(out)
    python = version_dir / "py" / "bin" / "python3"
    script = """
import json
import pathlib
import sys
import sysconfig

import sw_core.version as version

loaded = pathlib.Path(version.__file__).resolve().parent
installed = pathlib.Path(sysconfig.get_path("purelib")).resolve() / "sw_core"
bundled = pathlib.Path(sys.argv[1]).resolve()
print(json.dumps({
    "loaded": str(loaded),
    "installed": str(installed),
    "loaded_fingerprint": version.compute_code_fingerprint(str(loaded)),
    "installed_fingerprint": version.compute_code_fingerprint(str(installed)),
    "bundled_fingerprint": version.compute_code_fingerprint(str(bundled)),
}))
"""
    result = subprocess.run(
        [
            str(python),
            "-I",
            "-B",
            "-c",
            script,
            str(version_dir / "py" / "sw_core"),
        ],
        cwd=str(REPO),
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    fingerprints = json.loads(result.stdout)
    assert Path(fingerprints["loaded"]) == Path(fingerprints["installed"]), (
        "隔離的 bundle runtime 必須載入 site-packages 內 daemon 使用的 sw_core"
    )
    assert fingerprints["loaded_fingerprint"] == fingerprints["installed_fingerprint"]
    assert fingerprints["loaded_fingerprint"] == fingerprints["bundled_fingerprint"]
    assert _manifest(out)["components"]["daemon"]["code_fingerprint"] == fingerprints[
        "loaded_fingerprint"
    ]


def _isolated_setup_env(work: Path) -> dict[str, str]:
    """隔離 setup 子程序，避免碰到 production daemon、使用者設定與真實 systemctl。"""
    env = dict(os.environ)
    for key in list(env):
        if key.startswith("SERIALWRAP_"):
            del env[key]
    dirs = {
        "SERIALWRAP_STATE_DIR": work / "state",
        "SERIALWRAP_RUN_DIR": work / "run",
        "SERIALWRAP_WAL_DIR": work / "wal",
        "SERIALWRAP_CONFIG_DIR": work / "config",
        "SERIALWRAP_LOG_DIR": work / "blog",
        "SERIALWRAP_EVENTS_DIR": work / "events.d",
        "SERIALWRAP_EVENTS_RUNTIME_DIR": work / "events-rt",
        "SERIALWRAP_BY_ID_DIR": work / "by-id",
        "SERIALWRAP_BY_PATH_DIR": work / "by-path",
    }
    for name, path in dirs.items():
        path.mkdir(parents=True, exist_ok=True)
        env[name] = str(path)
    home = work / "home"
    home.mkdir(parents=True, exist_ok=True)
    env["HOME"] = str(home)
    env["XDG_CONFIG_HOME"] = str(work / "xdg-config")
    env["XDG_STATE_HOME"] = str(work / "xdg-state")
    (work / "xdg-config").mkdir(parents=True, exist_ok=True)
    (work / "xdg-state").mkdir(parents=True, exist_ok=True)
    for key in ("XDG_RUNTIME_DIR", "XDG_DATA_HOME", "SW_BUNDLE"):
        env.pop(key, None)
    bin_dir = work / "exec_bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    sw_link = bin_dir / "serialwrap"
    if not sw_link.exists():
        sw_link.symlink_to(REPO / "serialwrap")
    stubs = REPO / "tests" / "contract_blackbox" / "stubs" / "bin"
    env["PATH"] = os.pathsep.join([str(bin_dir), str(stubs), "/usr/bin", "/bin"])
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def _serve_ping_without_fingerprint(sock_path: Path) -> tuple[socket.socket, threading.Thread]:
    """回應 ping／status／flashing，且不帶 code_fingerprint；收到 stop 後結束。"""
    sock_path.parent.mkdir(parents=True, exist_ok=True)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    srv.listen(5)
    srv.settimeout(1.0)

    def serve() -> None:
        while True:
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                data = conn.recv(1024)
                if b"health.ping" in data:
                    conn.sendall(b'{"ok":true}\n')
                elif b"health.status" in data:
                    conn.sendall(b'{"ok":true,"pid":4321}\n')
                elif b"mcu.status" in data:
                    conn.sendall(b'{"ok":true,"flashing":false}\n')
                elif b"daemon.stop" in data:
                    conn.sendall(b'{"ok":true,"stopping":true}\n')
                    conn.close()
                    break
                conn.close()
            except OSError:
                break
        try:
            srv.close()
        except OSError:
            pass

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    return srv, thread


def _normalize_setup_text(text: str, work: Path) -> str:
    normalized = text.replace(str(work), "<work>")
    return re.sub(r"/tmp/[^\"'\s\\]+", "<tmp>", normalized)


def test_s1m_x2_copied_cli_setup_matches_python_daemon_code(bundle, tmp_path: Path):
    """複製離開 manifest 的 bundle CLI，setup --user 的 daemon_code 必須與 Python 基線相同。

    A/B reconcile 故意不讓執行檔旁留下 release-manifest.json，以免走安裝／更新流程。
    裁決仍要求 CLI 指紋等於 bundle 內 Python daemon 程式碼指紋；mock daemon 不回報指紋時，
    兩邊都要給 mode_transition／daemon_no_fingerprint，且 installed 為同一指紋。
    """
    from sw_core.version import compute_code_fingerprint

    out = bundle.out()
    # mkbundle 只在 cargo 期間寫入真指紋，結束後必須還原占位，工作樹不得留下本次指紋。
    stamp = REPO / "crates" / "sw-cli" / "src" / "embedded_code_fingerprint.bin"
    assert stamp.read_bytes() == b"SWFP1:000000000000"
    manifest_fp = _manifest(out)["components"]["daemon"]["code_fingerprint"]
    assert manifest_fp == compute_code_fingerprint()
    source = _vdir(out) / "bin" / "serialwrap"
    copied = tmp_path / "rust-cli" / "bin" / "serialwrap"
    copied.parent.mkdir(parents=True)
    shutil.copy2(source, copied)
    assert not (copied.resolve().parent.parent / "release-manifest.json").is_file()

    version = subprocess.run(
        [str(copied), "--version"],
        cwd=str(REPO),
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert version.returncode == 0, version.stderr
    assert version.stdout.strip() == f"serialwrap {VERSION} (code {manifest_fp})"

    results: dict[str, str] = {}
    for label, argv in (
        ("python", [str(REPO / "serialwrap")]),
        ("cli", [str(copied)]),
    ):
        work = tmp_path / label
        work.mkdir()
        env = _isolated_setup_env(work)
        sock_path = Path(env["SERIALWRAP_RUN_DIR"]) / "serialwrapd.sock"
        srv, thread = _serve_ping_without_fingerprint(sock_path)
        try:
            proc = subprocess.run(
                [*argv, "setup", "--user"],
                cwd=str(REPO),
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
        finally:
            try:
                srv.close()
            except OSError:
                pass
            join_or_fail(thread)
        assert proc.returncode == 0, f"{label} stderr={proc.stderr} stdout={proc.stdout}"
        results[label] = _normalize_setup_text(proc.stdout, work)

    assert results["cli"] == results["python"]
    payload = json.loads(results["python"])
    assert payload["daemon_code"] == {
        "action": "mode_transition",
        "daemon": None,
        "installed": manifest_fp,
        "reason": "daemon_no_fingerprint",
        "stale": True,
    }


def test_bin_serialwrap_is_symlink_into_versions(bundle):
    out = bundle.out()
    link = out / "bin" / "serialwrap"
    assert link.is_symlink(), f"bin/serialwrap 必須為 symlink：{link}"
    assert Path(os.path.realpath(link)) == Path(
        os.path.realpath(out / "versions" / VERSION / "bin" / "serialwrap")
    )


def test_out_path_with_spaces(bundle):
    assert " " in str(bundle.out())


def test_venv_python_runs_cli_version(bundle):
    out = bundle.out()
    py = out / "versions" / VERSION / "py" / "bin" / "python3"
    r = subprocess.run(
        [str(py), "-I", "-B", "-m", "sw_core.cli", "--version"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 0, r.stderr
    assert r.stdout.strip() == _expected_python_version(VERSION)


def test_cli_sha256_matches_binary_file(bundle):
    out = bundle.out()
    cli = _manifest(out)["components"]["cli"]
    assert cli["implementation"] == "rust"
    assert cli["path"] == "bin/serialwrap"
    assert cli["sha256"] == _sha256(out / "versions" / VERSION / "bin" / "serialwrap")


def test_tree_sha256_matches_p1_package_tree(bundle):
    out = bundle.out()
    comp = _manifest(out)["components"]
    expected = subprocess.run(
        [sys.executable, "-c", "import sw_core.release_manifest as m; print(m.package_tree_sha256())"],
        cwd=str(REPO),
        capture_output=True,
        text=True,
        check=False,
    )
    assert expected.returncode == 0, expected.stderr
    tree = expected.stdout.strip()
    assert comp["python_cli_delegate"]["tree_sha256"] == tree
    assert comp["daemon"]["package"]["tree_sha256"] == tree


def test_python_cli_delegate_entry_and_runtime_version(bundle):
    out = bundle.out()
    pcd = _manifest(out)["components"]["python_cli_delegate"]
    assert pcd["entry"] == ["py/bin/python3", "-I", "-B", "-m", "sw_core.cli"]
    assert pcd["runtime_python_version"] == _meta_python_version()


def test_daemon_block_fields_nonempty_and_dev_bundle_shape(bundle):
    out = bundle.out()
    d = _manifest(out)["components"]["daemon"]
    assert d["implementation"] == "python", "預設 Stage 1 dev bundle 必須維持 Python daemon"
    assert d["entry"] == ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"]
    assert d["git_revision"]
    assert d["launcher"]["sha256"] and d["runtime"]["sha256"] and d["package"]["tree_sha256"]
    # dev bundle 的 Rust launcher 指向版本目錄內的 serialwrapd，且不含 wheel。
    launcher = out / "versions" / VERSION / "bin" / "serialwrapd"
    assert d["launcher"]["path"] == "bin/serialwrapd"
    assert d["launcher"]["sha256"] == _sha256(launcher)
    assert d["package"]["wheel_sha256"] is None
    assert d["runtime"]["python_version"] == _meta_python_version()


def test_bundle_runtime_contains_isolated_pyyaml(bundle, tmp_path):
    """daemon bundle 自帶 PyYAML，且隔離執行時不依賴宿主 site-packages。"""
    out = bundle.out()
    py_dir = out / "versions" / VERSION / "py"
    pyvenv_cfg = (py_dir / "pyvenv.cfg").read_text(encoding="utf-8").lower()
    assert "include-system-site-packages = false" in pyvenv_cfg
    python = py_dir / "bin" / "python3"
    result = subprocess.run(
        [str(python), "-I", "-B", "-c", "import pathlib, yaml; print(pathlib.Path(yaml.__file__).resolve())"],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "PYTHONPATH": str(tmp_path / "host-site-packages")},
    )
    assert result.returncode == 0, result.stderr
    assert str(py_dir.resolve()) in result.stdout, result.stdout


def test_manifest_top_level_and_pairing(bundle):
    out = bundle.out()
    m = _manifest(out)
    assert m["schema_version"] == 1
    assert m["stage"] == "1A"
    assert m["bundle_version"] == VERSION
    assert m["pairing"] == {"rule": "exact", "cli_version": VERSION, "daemon_version": VERSION}


def test_stage2_dev_bundle_manifest_selects_rust_daemon(stage2_bundle):
    """Stage 2 bundle 必須宣告 Rust daemon，且保持凍結 manifest schema 與 state 相容識別。"""
    import jsonschema

    out = stage2_bundle.out()
    manifest = _manifest(out)
    daemon = manifest["components"]["daemon"]
    assert manifest["stage"] == "rust-2-dev"
    assert daemon["implementation"] == "rust"
    assert daemon["state_schema"] == "python-state-v0"
    assert daemon["entry"] == ["bin/serialwrapd"]
    launcher = out / "versions" / VERSION / "bin" / "serialwrapd"
    assert daemon["launcher"]["path"] == "bin/serialwrapd"
    assert daemon["launcher"]["sha256"] == _sha256(launcher)
    assert daemon["code_fingerprint"] == _sha256(launcher)[:12]
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    fingerprint_description = schema["properties"]["components"]["properties"]["daemon"]["properties"]["code_fingerprint"]["description"]
    assert "SHA-256 的前 12 位" in fingerprint_description
    assert "launcher.sha256" in fingerprint_description
    errors = list(jsonschema.validators.validator_for(schema)(schema).iter_errors(manifest))
    assert not errors, "; ".join(f"{list(error.absolute_path)}: {error.message}" for error in errors)


def test_stage2_daemon_rpc_reports_bundle_fingerprint(stage2_bundle, tmp_path: Path) -> None:
    """Stage 2 daemon 從相鄰 manifest 載入啟動指紋並由 health.ping 回報。"""
    out = stage2_bundle.out()
    manifest = _manifest(out)
    expected = manifest["components"]["daemon"]["code_fingerprint"]
    launcher = out / "bin" / "serialwrapd"
    env = _harness_env(tmp_path / "isolated")
    sockdir = Path(tempfile.mkdtemp(prefix="swd-", dir=tempfile.gettempdir()))
    proc: subprocess.Popen | None = None
    try:
        sock = sockdir / "s"
        with open(tmp_path / "stage2-daemon.log", "w", encoding="utf-8") as log:
            proc = subprocess.Popen(
                [
                    str(launcher),
                    "--socket", str(sock),
                    "--lock", str(sockdir / "l"),
                    "--profile-dir", str(tmp_path / "profiles"),
                ],
                env=env,
                cwd=str(tmp_path),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            ping = _wait_ready(str(sock), proc)
            assert ping.get("code_fingerprint") == expected, ping
            _send_rpc(str(sock), "daemon.stop", {})
            proc.wait(timeout=20)
    finally:
        if proc is not None and proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
        shutil.rmtree(sockdir, ignore_errors=True)


def test_windows_stage2_manifest_uses_rust_daemon_binary_fingerprint(tmp_path: Path) -> None:
    """Windows Stage 2 manifest 的 daemon 身分必須取自 Rust 執行檔摘要。"""
    import jsonschema

    version_dir = tmp_path / "bundle" / "versions" / VERSION
    py_dir = version_dir / "py"
    bin_dir = version_dir / "bin"
    py_dir.mkdir(parents=True)
    bin_dir.mkdir(parents=True)
    shutil.copytree(
        REPO / "sw_core",
        py_dir / "sw_core",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    for path, content in (
        (py_dir / "python.exe", b"embedded-python-fixture"),
        (bin_dir / "serialwrap.exe", b"rust-cli-fixture"),
        (bin_dir / "serialwrapd.exe", b"rust-daemon-fixture"),
        (bin_dir / "serialwrap-share.exe", b"rust-share-fixture"),
    ):
        path.write_bytes(content)
    daemon_fingerprint = _sha256(bin_dir / "serialwrapd.exe")[:12]
    script = r"""
import importlib.util
import sys
from pathlib import Path

version_dir, source_root, version, fingerprint = sys.argv[1:]
sys.path.insert(0, str(Path(version_dir) / "py"))
helper_path = Path(source_root) / "scripts" / "rust" / "mkbundle_windows.py"
spec = importlib.util.spec_from_file_location("mkbundle_windows", helper_path)
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)
sys.argv = [
    str(helper_path), "manifest",
    "--version-dir", version_dir,
    "--source-root", source_root,
    "--version", version,
    "--git-revision", "0123456789abcdef0123456789abcdef01234567",
    "--contract-revision", "89abcdef0123456789abcdef0123456789abcdef",
    "--expected-fingerprint", fingerprint,
    "--stage", "2",
]
raise SystemExit(helper.main())
"""
    result = subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-c",
            script,
            str(version_dir),
            str(REPO),
            VERSION,
            daemon_fingerprint,
        ],
        cwd=str(REPO),
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr

    manifest = json.loads((version_dir / "release-manifest.json").read_text(encoding="utf-8"))
    daemon = manifest["components"]["daemon"]
    assert manifest["stage"] == "rust-2"
    assert daemon["implementation"] == "rust"
    assert daemon["entry"] == ["bin/serialwrapd.exe"]
    assert daemon["launcher"]["sha256"] == _sha256(bin_dir / "serialwrapd.exe")
    assert daemon["code_fingerprint"] == daemon_fingerprint
    share = manifest["components"]["share"]
    assert share["helper"] == {"path": "bin/serialwrap-share.exe", "sha256": _sha256(bin_dir / "serialwrap-share.exe")}
    assert share["provider"]["name"] == "cloudflared"
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    errors = list(jsonschema.validators.validator_for(schema)(schema).iter_errors(manifest))
    assert not errors, "; ".join(f"{list(error.absolute_path)}: {error.message}" for error in errors)


def test_windows_stage2_manifest_records_com0com_and_sums_files(tmp_path: Path) -> None:
    root = tmp_path / "windows-stage2-com0com"
    _make_windows_stage2_validator_fixture(
        root, b"rust-daemon-fixture", b"rust-cli-fixture", with_com0com=True
    )
    version_dir = root / "versions" / VERSION
    manifest = json.loads((version_dir / "release-manifest.json").read_text(encoding="utf-8"))
    component = manifest["components"]["com0com"]
    assert component == {
        "optional": True,
        "default_selected": False,
        "requires_elevation": True,
        "experimental": True,
        "version": "3.0.0.0",
        "path": "optional/com0com/",
        "sha256": _com0com_digest(version_dir),
        "license": "GPL-2.0",
        "license_file": "optional/com0com/LICENSE-GPLv2.txt",
        "source_offer_file": "optional/com0com/SOURCE.md",
        "provenance_file": "optional/com0com/PROVENANCE.json",
        "helper": {
            "path": "bin/sw-com0com-helper.exe",
            "sha256": hashlib.sha256(b"fixture-helper").hexdigest(),
        },
        "default_pair": ["COM20", "COM21"],
    }
    sum_paths = {
        line.split("  ", 1)[1]
        for line in (version_dir / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    }
    expected_paths = {
        f"optional/com0com/{path.relative_to(COM0COM_FIXTURE).as_posix()}"
        for path in COM0COM_FIXTURE.rglob("*")
        if path.is_file()
    }
    expected_paths.update(f"optional/com0com/{name}" for name in _required_com0com_files())
    expected_paths.add("bin/sw-com0com-helper.exe")
    assert expected_paths <= sum_paths
    accepted = _validate_windows_stage2_bundle(root, require_com0com=True)
    assert accepted.returncode == 0, accepted.stderr


def test_windows_bundle_from_the_builder_yields_the_share_script_for_every_release_route(tmp_path: Path) -> None:
    """issue 414：正式的 manifest → validate → zip 輸出，直接交給發布用的 share-script；全程沒有手寫的 manifest。"""
    root = tmp_path / f"serialwrap-{VERSION}-windows-x86_64"
    _make_windows_stage2_validator_fixture(root, b"rust-daemon-fixture", b"rust-cli-fixture", with_com0com=True)
    accepted = _validate_windows_stage2_bundle(root, require_com0com=True)
    assert accepted.returncode == 0, accepted.stderr
    zip_path = tmp_path / f"{root.name}.zip"
    zipped = _run_windows_bundle_helper("zip", "--bundle-root", str(root), "--output", str(zip_path))
    assert zipped.returncode == 0, zipped.stderr
    provider = _manifest(root)["components"]["share"]["provider"]
    for tag in (f"v{VERSION}-rc.1", f"v{VERSION}"):
        out = tmp_path / f"{tag}.ps1"
        result = subprocess.run(
            [sys.executable, str(REPO / "scripts/rust/release_assets.py"), "share-script",
             "--tag", tag, "--bundle", str(zip_path), "--out", str(out)],
            cwd=REPO, capture_output=True, text=True, timeout=120, check=False,
        )
        assert result.returncode == 0, result.stderr
        script = out.read_text(encoding="utf-8-sig")
        assert f"/releases/download/{tag}/{zip_path.name}" in script
        for pinned in (_sha256(zip_path), provider["url"], provider["sha256"], provider["url"].rsplit("/", 1)[1]):
            assert f"'{pinned}'" in script
        assert _sha256(out) in result.stdout.lower(), "Release 頁面的一行命令要釘住剛產生的腳本"


def test_windows_com0com_manifest_digest_loads_in_python_isolated_mode(tmp_path: Path) -> None:
    root = tmp_path / "windows-stage2-isolated-com0com"
    _make_windows_stage2_validator_fixture(
        root, b"rust-daemon-fixture", b"rust-cli-fixture", with_com0com=True
    )
    version_dir = root / "versions" / VERSION
    helper = version_dir / "bin" / "sw-com0com-helper.exe"
    isolated_call = """
import importlib.util
import pathlib
import sys

module_path = pathlib.Path(sys.argv[1])
spec = importlib.util.spec_from_file_location("mkbundle_windows", module_path)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
version_dir = pathlib.Path(sys.argv[2])
record = module._com0com_manifest_record(
    version_dir,
    version_dir / "optional" / "com0com",
    pathlib.Path(sys.argv[3]),
)
print(record["sha256"])
"""
    result = subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-c",
            isolated_call,
            str(REPO / "scripts/rust/mkbundle_windows.py"),
            str(version_dir),
            str(helper),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == _com0com_digest(version_dir)


def test_extract_com0com_uses_explicit_seven_zip_path(tmp_path: Path) -> None:
    archive_path = tmp_path / "com0com-fixture.zip"
    with zipfile.ZipFile(archive_path, "w") as archive:
        archive.writestr("Setup_com0com_v3.0.0.0_W7_x64_signed.exe", b"fixture installer")
    fake_7z = tmp_path / "fake-7z"
    fake_7z.write_text(
        "#!/bin/sh\n"
        "for arg in \"$@\"; do case \"$arg\" in -o*) out=\"${arg#-o}\";; esac; done\n"
        "mkdir -p \"$out\"\n"
        "for name in setupc.exe setup.dll com0com.inf cncport.inf comport.inf com0com.sys com0com.cat; do\n"
        "  printf '%s' \"fixture-$name\" > \"$out/$name\"\n"
        "done\n",
        encoding="utf-8",
    )
    fake_7z.chmod(0o755)
    destination = tmp_path / "optional" / "com0com"
    result = subprocess.run(
        [
            sys.executable,
            str(REPO / "scripts/rust/extract_com0com.py"),
            str(archive_path),
            str(destination),
            "--provenance",
            str(REPO / "packaging/com0com/PROVENANCE.json"),
            "--fixture",
            "--seven-zip",
            str(fake_7z),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert (destination / "com0com.sys").read_bytes() == b"fixture-com0com.sys"


def test_windows_stage2_validator_requires_com0com(tmp_path: Path) -> None:
    root = tmp_path / "windows-stage2-without-com0com"
    _make_windows_stage2_validator_fixture(root, b"rust-daemon-fixture", b"rust-cli-fixture")
    rejected = _validate_windows_stage2_bundle(root, require_com0com=True)
    assert rejected.returncode == 1
    assert "com0com" in rejected.stderr.lower()


@pytest.mark.parametrize("change", ["missing", "edited"])
def test_windows_stage2_validator_requires_the_license_list(tmp_path: Path, change: str) -> None:
    """授權清單缺少或與 repo 提交的版本不同時拒收，即使內層 SHA256SUMS 自洽（v053 M7）。"""
    root = tmp_path / "windows-stage2-licenses"
    _make_windows_stage2_validator_fixture(root, b"rust-daemon-fixture", b"rust-cli-fixture")
    assert _validate_windows_stage2_bundle(root).returncode == 0
    version_dir = root / "versions" / VERSION
    sums = version_dir / "SHA256SUMS"
    old = _sha256(version_dir / LICENSE_FILE)
    lines = sums.read_text(encoding="utf-8")
    assert f"{old}  {LICENSE_FILE}\n" in lines
    if change == "missing":
        (version_dir / LICENSE_FILE).unlink()
        lines = lines.replace(f"{old}  {LICENSE_FILE}\n", "")
    else:
        with (version_dir / LICENSE_FILE).open("ab") as handle:
            handle.write(b"extra\n")
        lines = lines.replace(old, _sha256(version_dir / LICENSE_FILE))
    sums.write_bytes(lines.encode("utf-8"))
    rejected = _validate_windows_stage2_bundle(root)
    assert rejected.returncode == 1, rejected.stdout
    assert LICENSE_FILE in rejected.stderr and "SHA256SUMS" not in rejected.stderr


def test_windows_stage2_validator_rejects_com0com_digest_mismatches(tmp_path: Path) -> None:
    root = tmp_path / "windows-stage2-com0com-hashes"
    _make_windows_stage2_validator_fixture(
        root, b"rust-daemon-fixture", b"rust-cli-fixture", with_com0com=True
    )
    manifest_path = root / "versions" / VERSION / "release-manifest.json"
    correct = json.loads(manifest_path.read_text(encoding="utf-8"))["components"]["com0com"]
    for key in ("sha256", "helper.sha256"):
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        target = manifest["components"]["com0com"]
        if key == "sha256":
            target[key] = "0" * 64
        else:
            target["helper"]["sha256"] = "1" * 64
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        rejected = _validate_windows_stage2_bundle(root)
        assert rejected.returncode == 1, rejected.stdout
        assert "com0com" in rejected.stderr.lower(), rejected.stderr
        manifest["components"]["com0com"] = correct
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

    for missing_payload in _required_com0com_files():
        missing_root = tmp_path / f"windows-stage2-missing-{missing_payload}"
        _make_windows_stage2_validator_fixture(
            missing_root, b"rust-daemon-fixture", b"rust-cli-fixture", with_com0com=True
        )
        version_dir = missing_root / "versions" / VERSION
        (version_dir / "optional" / "com0com" / missing_payload).unlink()
        _refresh_windows_stage2_validator_fixture(
            missing_root,
            b"rust-daemon-fixture",
            b"rust-cli-fixture",
            with_com0com=True,
            copy_com0com_fixture=False,
            populate_com0com_payload=False,
        )
        rejected = _validate_windows_stage2_bundle(missing_root, require_com0com=True)
        assert rejected.returncode == 1, rejected.stdout
        assert "com0com" in rejected.stderr.lower(), rejected.stderr
        assert missing_payload in rejected.stderr, rejected.stderr


def test_windows_stage2_validator_rejects_parity_hook_in_unknown_executable(tmp_path: Path) -> None:
    """共用 parity hook 只允許出現在 CLI 與 daemon，不得藉未知執行檔放行。"""
    daemon = b"rust-daemon-fixture\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"
    cli = b"rust-cli-fixture\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"
    root = tmp_path / "windows-stage2"
    _make_windows_stage2_validator_fixture(root, daemon, cli)
    helper = root / "bin" / "serialwrap-helper.exe"
    helper.write_bytes(b"helper-fixture\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH")

    rejected = _validate_windows_stage2_bundle(root)
    assert rejected.returncode == 1, rejected.stdout
    assert helper.as_posix() in rejected.stderr
    assert "SERIALWRAP_TEST_SYSTEM_CONFIG_PATH" in rejected.stderr


def test_windows_stage2_validator_allows_only_daemon_parity_hooks(tmp_path: Path) -> None:
    """CLI 與 daemon 共用系統設定路徑；其餘三個 parity hook 僅 daemon 可用。"""
    allowed_daemon = (
        b"SERIALWRAP_TEST_DEVICE_ALLOWLIST",
        b"SERIALWRAP_TEST_SYSTEM_CONFIG_PATH",
        b"SERIALWRAP_TEST_KILL_AFTER_SAVE",
        b"SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE",
    )
    daemon = b"rust-daemon-fixture\0" + b"\0".join(allowed_daemon)
    cli = b"rust-cli-fixture\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"
    root = tmp_path / "windows-stage2"
    _make_windows_stage2_validator_fixture(root, daemon, cli)

    accepted = _validate_windows_stage2_bundle(root)
    assert accepted.returncode == 0, accepted.stderr
    assert "無測試鉤子" in accepted.stdout

    for forbidden, marker in (
        (b"SERIALWRAP_TEST_UNAPPROVED_HOOK", "SERIALWRAP_TEST_UNAPPROVED_HOOK"),
        (b"SERIALWRAP_TEST_DEVICE_ALLOWLIST_EXTRA", "SERIALWRAP_TEST_DEVICE_ALLOWLIST_EXTRA"),
        (b"SERIALWRAP_TEST_DEVICE_ALLOWLISTmissing", "SERIALWRAP_TEST_DEVICE_ALLOWLISTmissing"),
        (b"SERIALWRAP_TEST_SYSTEM_CONFIG_PATHconfig.yaml", "SERIALWRAP_TEST_SYSTEM_CONFIG_PATHconfig"),
        (
            b"SERIALWRAP_TEST_KILL_AFTER_SAVESERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVETraceback (most call last):",
            "SERIALWRAP_TEST_KILL_AFTER_SAVESERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVETraceback",
        ),
        (b"SW_TEST_UPDATE_FUTURE_HOOK", "SW_TEST_UPDATE_FUTURE_HOOK"),
    ):
        for bad_daemon, bad_cli in (
            (daemon + b"\0" + forbidden, cli),
            (daemon, cli + b"\0" + forbidden),
        ):
            _refresh_windows_stage2_validator_fixture(root, bad_daemon, bad_cli)
            rejected = _validate_windows_stage2_bundle(root)
            assert rejected.returncode == 1, rejected.stdout
            assert marker in rejected.stderr

    for daemon_only in (
        b"SERIALWRAP_TEST_DEVICE_ALLOWLIST",
        b"SERIALWRAP_TEST_KILL_AFTER_SAVE",
        b"SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE",
    ):
        _refresh_windows_stage2_validator_fixture(root, daemon, cli + b"\0" + daemon_only)
        cli_rejected = _validate_windows_stage2_bundle(root)
        assert cli_rejected.returncode == 1, cli_rejected.stdout
        assert "serialwrap.exe" in cli_rejected.stderr
        assert daemon_only.decode() in cli_rejected.stderr


def test_doctor_via_bundle_reports_version_pairing(bundle, tmp_path):
    out = bundle.out()
    harness_dir = str(REPO / "tests" / "contract_blackbox")
    if harness_dir not in sys.path:
        sys.path.insert(0, harness_dir)
    from bb_harness import isolated_env

    env = isolated_env(tmp_path)
    r = subprocess.run(
        [str(out / "bin" / "serialwrap"), "doctor"],
        env=env,
        capture_output=True,
        timeout=120,
        check=False,
    )
    report = json.loads(r.stdout)
    checks = report if isinstance(report, list) else report.get("checks", [])
    version_pairing = next(
        (item for item in checks if item.get("check") == "version_pairing"), None
    )
    assert version_pairing is not None, (
        f"doctor 輸出缺少 version_pairing：{r.stdout!r}；stderr={r.stderr!r}"
    )
    assert version_pairing["mismatches"] == ["daemon_unreachable"]


def test_windows_target_is_rejected_before_build(tmp_path):
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    cargo_called = tmp_path / "cargo-called"
    fake_rustc = fake_bin / "rustc"
    fake_rustc.write_text(
        "#!/bin/sh\nprintf 'host: x86_64-unknown-linux-gnu\\n'\n",
        encoding="utf-8",
    )
    fake_rustc.chmod(0o755)
    fake_cargo = fake_bin / "cargo"
    fake_cargo.write_text(
        "#!/bin/sh\n: > \"$SW_CARGO_CALLED\"\nexit 0\n",
        encoding="utf-8",
    )
    fake_cargo.chmod(0o755)
    env = dict(
        os.environ,
        PATH=f"{fake_bin}{os.pathsep}{os.environ['PATH']}",
        SW_CARGO_CALLED=str(cargo_called),
    )

    result = subprocess.run(
        [
            str(MKBUNDLE),
            "--dev",
            "--target",
            "x86_64-pc-windows-gnu",
            "--out",
            str(tmp_path / "windows-bundle"),
        ],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )

    assert result.returncode == 2, result.stderr
    assert "P3-T17" in result.stderr
    assert not cargo_called.exists()


def _cargo_feature_names(recorded: str) -> list[str]:
    """從 fake cargo 逐行記錄的 argv 取出 `--features` 的 feature 名稱。"""
    argv = recorded.splitlines()
    names: list[str] = []
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "--features":
            assert index + 1 < len(argv), recorded
            names.extend(part for part in argv[index + 1].split(",") if part)
            index += 2
            continue
        prefix = "--features="
        if arg.startswith(prefix):
            names.extend(part for part in arg[len(prefix):].split(",") if part)
        index += 1
    return names


def _enables_test_fakes(name: str) -> bool:
    return name == "test-fakes" or name.endswith("/test-fakes")


def _assert_release_cargo_omits_test_fakes(recorded: str) -> None:
    """正式配方不得啟用 test-fakes。

    mkbundle 傳的是分開的 `--features` 與 `test-fakes` 兩個參數，整段 argv
    不會出現 `sw-cli/test-fakes` 這個字串；只搜那個字串時，加回 feature 仍會通過。
    """
    names = _cargo_feature_names(recorded)
    assert not any(_enables_test_fakes(name) for name in names), recorded
    assert "sw-cli/test-fakes" not in recorded


@pytest.mark.parametrize(
    "recorded",
    [
        "build\n-p\nsw-cli\n-p\nsw-daemon\n--features\ntest-fakes\n--release\n",
        "build\n-p\nsw-cli\n--features=test-fakes\n--release\n",
        "build\n-p\nsw-cli\n--features\nsw-pal/test-fakes,test-fakes\n--release\n",
    ],
)
def test_release_feature_guard_rejects_test_fakes_feature_args(recorded: str):
    """舊守門只找 `sw-cli/test-fakes` 字串；feature 分成獨立 argv 時必須仍失敗。"""
    assert "sw-cli/test-fakes" not in recorded
    with pytest.raises(AssertionError):
        _assert_release_cargo_omits_test_fakes(recorded)


def test_release_bundle_build_does_not_enable_test_fakes(tmp_path):
    """正式 bundle 的 cargo invocation 不得啟用 setup 故障注入 feature。"""
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    cargo_args = tmp_path / "cargo-args"
    fake_rustc = fake_bin / "rustc"
    fake_rustc.write_text("#!/bin/sh\nprintf 'host: x86_64-unknown-linux-gnu\\n'\n", encoding="utf-8")
    fake_rustc.chmod(0o755)
    fake_git = fake_bin / "git"
    fake_git.write_text(
        "#!/bin/sh\n"
        "case \"$*\" in\n"
        "  *'status --porcelain --untracked-files=all'*) exit 0 ;;\n"
        "  *'rev-parse HEAD:contracts'*) printf '1111111111111111111111111111111111111111\\n' ;;\n"
        "  *'rev-parse HEAD'*) printf '2222222222222222222222222222222222222222\\n' ;;\n"
        "  *) exec /usr/bin/git \"$@\" ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    fake_git.chmod(0o755)
    fake_cargo = fake_bin / "cargo"
    fake_cargo.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$SW_CARGO_ARGS\"\nexit 0\n", encoding="utf-8")
    fake_cargo.chmod(0o755)
    env = dict(os.environ, PATH=f"{fake_bin}{os.pathsep}{os.environ['PATH']}", SW_CARGO_ARGS=str(cargo_args),
               CARGO_TARGET_DIR=str(tmp_path / "cargo-target"))

    result = subprocess.run(
        [str(MKBUNDLE), "--release-bundle", "--profile", "release", "--out", str(tmp_path / "release")],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )

    assert cargo_args.is_file(), result.stderr
    args = cargo_args.read_text(encoding="utf-8")
    _assert_release_cargo_omits_test_fakes(args)
    assert "--release" in args
    assert result.returncode != 0, "fake cargo 未產生 binaries，後續 bundle 組裝應 fail-closed"


def test_formal_stage2_build_passes_version_to_rust_daemon(tmp_path: Path) -> None:
    """正式 Stage 2 的第一段 Rust daemon build 必須使用 bundle 版本覆寫。"""
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    trace = tmp_path / "cargo-trace"
    fake_rustc = fake_bin / "rustc"
    fake_rustc.write_text("#!/bin/sh\nprintf 'host: x86_64-unknown-linux-gnu\\n'\n", encoding="utf-8")
    fake_rustc.chmod(0o755)
    fake_git = fake_bin / "git"
    fake_git.write_text(
        "#!/bin/sh\n"
        "case \"$*\" in\n"
        "  *'status --porcelain --untracked-files=all'*) exit 0 ;;\n"
        "  *'rev-parse HEAD:contracts'*) printf '1111111111111111111111111111111111111111\\n' ;;\n"
        "  *'rev-parse HEAD'*) printf '2222222222222222222222222222222222222222\\n' ;;\n"
        "  *) exec /usr/bin/git \"$@\" ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    fake_git.chmod(0o755)
    fake_cargo = fake_bin / "cargo"
    fake_cargo.write_text(
        "#!/bin/sh\n"
        "printf 'SW_BUNDLE_VERSION=%s\\nARGV=%s\\n' \"${SW_BUNDLE_VERSION-<unset>}\" \"$*\" >> \"$SW_CARGO_TRACE\"\n"
        "exit 0\n",
        encoding="utf-8",
    )
    fake_cargo.chmod(0o755)
    env = dict(
        os.environ,
        PATH=f"{fake_bin}{os.pathsep}{os.environ['PATH']}",
        SW_CARGO_TRACE=str(trace),
        SW_BUNDLE_VERSION="inherited-stale-version",
        CARGO_TARGET_DIR=str(tmp_path / "cargo-target"),
    )

    result = subprocess.run(
        [
            str(MKBUNDLE),
            "--release-bundle",
            "--profile",
            "release",
            "--stage",
            "2",
            "--version-override",
            "0.5.0",
            "--out",
            str(tmp_path / "release-stage2"),
        ],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )

    assert trace.is_file(), result.stderr
    calls = trace.read_text(encoding="utf-8")
    assert "SW_BUNDLE_VERSION=0.5.0" in calls, calls
    assert "ARGV=build -p sw-daemon --release" in calls, calls
    assert result.returncode != 0, "fake cargo 未產生 daemon，後續 bundle 組裝應 fail-closed"


def _run_release_bundle_stage1_with_fake_cargo(tmp_path: Path, target_dir: str) -> tuple[subprocess.CompletedProcess, Path]:
    """Stage 1 正式候選依序呼叫 daemon、CLI、分享連線端三次 cargo；假 cargo 不產生執行檔，只留下逐次的 argv 軌跡。"""
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    trace = tmp_path / "cargo-trace"
    (fake_bin / "rustc").write_text("#!/bin/sh\nprintf 'host: x86_64-unknown-linux-gnu\\n'\n", encoding="utf-8")
    (fake_bin / "git").write_text(
        "#!/bin/sh\n"
        "case \"$*\" in\n"
        "  *'status --porcelain --untracked-files=all'*) exit 0 ;;\n"
        "  *'rev-parse HEAD:contracts'*) printf '1111111111111111111111111111111111111111\\n' ;;\n"
        "  *'rev-parse HEAD'*) printf '2222222222222222222222222222222222222222\\n' ;;\n"
        "  *) exec /usr/bin/git \"$@\" ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    (fake_bin / "cargo").write_text("#!/bin/sh\nprintf 'ARGV=%s\\n' \"$*\" >> \"$SW_CARGO_TRACE\"\nexit 0\n", encoding="utf-8")
    for name in ("rustc", "git", "cargo"):
        (fake_bin / name).chmod(0o755)
    env = dict(os.environ, PATH=f"{fake_bin}{os.pathsep}{os.environ['PATH']}", SW_CARGO_TRACE=str(trace), CARGO_TARGET_DIR=target_dir)
    result = subprocess.run(
        [str(MKBUNDLE), "--release-bundle", "--profile", "release", "--stage", "1", "--out", str(tmp_path / "release-stage1")],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    return result, trace


def test_release_bundle_remaps_workspace_and_target_paths_in_every_cargo_call(tmp_path: Path) -> None:
    """R8（V053-16bb798-1）：除錯資訊（DW_AT_comp_dir 與行號表）會寫入絕對路徑，不同目錄建出的位元組因此不同。
    正式候選的每一次 cargo 呼叫（daemon、CLI、分享連線端各一）都要以 `--config` 把工作樹換成 /workspace、target 目錄換成 /target；
    設定用 `target.<host>.rustflags`（與 .cargo/config.toml 的 ICF／RELR 同一個鍵，陣列會合併；`build.rustflags` 會被前者蓋掉），
    且工作樹先於 target 目錄（target 在工作樹之內時，rustc 取最後符合的那條，較窄的 target 才不被工作樹吃掉）。"""
    target_dir = str(tmp_path / "cargo-target")
    result, trace = _run_release_bundle_stage1_with_fake_cargo(tmp_path, target_dir)
    assert trace.is_file(), result.stderr
    calls = trace.read_text(encoding="utf-8").splitlines()
    assert len(calls) == 3, calls
    expected = (
        "--config target.x86_64-unknown-linux-gnu.rustflags="
        f'["--remap-path-prefix={REPO}=/workspace","--remap-path-prefix={target_dir}=/target"]'
    )
    for call, package in zip(calls, ("sw-daemon", "sw-cli", "sw-share --bin serialwrap-share-client")):
        assert call.startswith(f"ARGV=build -p {package} --release"), call
        assert expected in call, call


def test_release_bundle_rejects_paths_that_cannot_be_quoted_in_the_remap_config(tmp_path: Path) -> None:
    """路徑含雙引號或反斜線時無法安全放進 TOML 字串：在任何 cargo 呼叫之前就停止，不得默默略過 remap。"""
    result, trace = _run_release_bundle_stage1_with_fake_cargo(tmp_path, str(tmp_path / 'cargo"target'))
    assert result.returncode == 2, result.stderr
    assert not trace.exists(), "不得已呼叫 cargo"
    assert "remap" in result.stderr


@pytest.fixture(scope="module")
def version_probe_target(tmp_path_factory) -> Path:
    """版本探測專用的 cargo target：反覆切換 SW_BUNDLE_VERSION，不得弄髒外層共用的 target。"""
    return tmp_path_factory.mktemp("version-probe-target")


def _compiled_proto_version(target_dir: Path, bundle_version: str | None) -> str:
    """以指定的 SW_BUNDLE_VERSION（None＝沒有設）編譯 sw-proto，回傳 `version()` 的原始輸出。"""
    _require_cargo()
    env = dict(os.environ, CARGO_TARGET_DIR=str(target_dir))
    env.pop("SW_BUNDLE_VERSION", None)
    if bundle_version is not None:
        env["SW_BUNDLE_VERSION"] = bundle_version
    result = subprocess.run(
        ["cargo", "run", "--quiet", "--locked", "-p", "sw-proto", "--example", "print_version"],
        cwd=REPO,
        env=env,
        capture_output=True,
        text=True,
        timeout=900,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout


@pytest.mark.parametrize(
    "bundle_version",
    ["9.8.7", " 9.8.7 ", "\u00a09.8.7\u3000"],
    ids=["plain", "surrounding-space", "surrounding-unicode-space"],
)
def test_version_override_reaches_daemon(version_probe_target: Path, bundle_version: str) -> None:
    """daemon 的 RPC `version` 取自 sw-proto `version()`；編譯時的 SW_BUNDLE_VERSION 必須到達它。"""
    assert _compiled_proto_version(version_probe_target, bundle_version) == "9.8.7\n"


@pytest.mark.parametrize(
    "bundle_version", [None, "", "  ", "\u00a0"], ids=["unset", "empty", "blank", "unicode-blank"]
)
def test_version_defaults_to_repo_version(version_probe_target: Path, bundle_version: str | None) -> None:
    """沒有設、空字串或只有空白都視同沒有覆寫，版本等於 repo 的 VERSION。"""
    assert _compiled_proto_version(version_probe_target, bundle_version) == f"{VERSION}\n"


def test_version_override_change_triggers_rebuild(version_probe_target: Path) -> None:
    """同一個 target 目錄改變或移除 SW_BUNDLE_VERSION 時必須重新編譯，不得沿用上一次的版本。"""
    seen = [_compiled_proto_version(version_probe_target, value) for value in ("1.2.3", "4.5.6", None)]
    assert seen == ["1.2.3\n", "4.5.6\n", f"{VERSION}\n"]


def test_bundle_version_env_has_single_rust_reader() -> None:
    """CLI 與 daemon 共用 sw-proto 的判斷；其他 crate 不得自行讀 SW_BUNDLE_VERSION。"""
    crates = REPO / "crates"
    sources = [*crates.glob("*/src/**/*.rs"), *crates.glob("*/build.rs")]
    readers = {
        path.relative_to(REPO).as_posix()
        for path in sources
        if "SW_BUNDLE_VERSION" in path.read_text(encoding="utf-8")
    }
    assert readers == {"crates/sw-proto/src/version.rs"}


# 可以提到版本覆寫的腳本。前兩支是打包腳本本身，內容由下方測試逐條限制；其餘只建測試用 bundle，
# 產物不能發布（publish_rc_assets.sh 只收 gate_shared.sh 記錄的候選）。
_VERSION_OVERRIDE_SCRIPTS = {
    "scripts/rust/mkbundle.sh",
    "scripts/rust/mkbundle-windows.ps1",
    "scripts/rust/gate_prereqs.sh",  # handoff 測試的舊版 dev bundle
    "scripts/rust/mk_ab_pair.py",  # Stage 3 A/B 配對
    "scripts/docker/run-upgrade.sh",  # 容器內升級驗證
}


def test_release_paths_never_override_version() -> None:
    """release.yml 與正式打包路徑只能用 repo 的 VERSION，不得覆寫版本。"""
    candidates = [REPO / "install.sh"]
    for top in (".github", "scripts", "packaging"):
        candidates += [p for p in (REPO / top).rglob("*") if p.is_file() and "__pycache__" not in p.parts]
    users = {
        path.relative_to(REPO).as_posix()
        for path in candidates
        if any(token in path.read_bytes() for token in (b"--version-override", b"SW_BUNDLE_VERSION"))
    }
    assert users <= _VERSION_OVERRIDE_SCRIPTS, sorted(users - _VERSION_OVERRIDE_SCRIPTS)

    # mkbundle.sh：版本只來自 --version-override 或 VERSION 檔，不採用外部環境變數。
    posix = MKBUNDLE.read_text(encoding="utf-8")
    assert set(re.findall(r"SW_BUNDLE_VERSION\S*", posix)) == {'SW_BUNDLE_VERSION="$VERSION"'}
    assert re.findall(r"^\s*(VERSION=.*)$", posix, re.M) == [
        r'''VERSION="${VERSION_OVERRIDE:-$(tr -d ' \n' < "$REPO_ROOT/VERSION")}"'''
    ]
    assert re.findall(r"^\s*(VERSION_OVERRIDE=.*)$", posix, re.M) == ['VERSION_OVERRIDE=""', 'VERSION_OVERRIDE="$2"']

    # mkbundle-windows.ps1：沒有覆寫參數，版本只來自 VERSION 檔（PowerShell 變數不分大小寫）。
    windows = (REPO / "scripts" / "rust" / "mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    assert re.findall(r"^.*SW_BUNDLE_VERSION.*$", windows, re.M) == [
        "            $env:SW_BUNDLE_VERSION = $Version"
    ]
    assert re.findall(r"^\s*(\$Version\s*=.*)$", windows, re.M | re.I) == [
        "$Version = (Get-Content -LiteralPath (Join-Path $SourceRoot 'VERSION') -Raw).Trim()"
    ]


def test_help_lists_supported_options_without_building():
    result = subprocess.run(
        [str(MKBUNDLE), "--help"],
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr
    for option in ("--target", "--profile", "--release-bundle", "--out", "--print-dir"):
        assert option in result.stdout


def test_mkbundle_respects_cargo_target_dir_override(tmp_path: Path) -> None:
    _require_cargo()
    result = subprocess.run(
        [
            "cargo",
            "test",
            "-p",
            "sw-cli",
            "--test",
            "mgmt_layout",
            "mkbundle_respects_cargo_target_dir_override",
            "--",
            "--ignored",
            "--exact",
        ],
        cwd=REPO,
        env=os.environ.copy(),
        capture_output=True,
        text=True,
        timeout=900,
        check=False,
    )
    assert result.returncode == 0, (
        "Rust mkbundle target-dir 回歸測試失敗："
        f"stdout={result.stdout}\nstderr={result.stderr}"
    )
    assert "1 passed" in result.stdout, (
        "pytest 必須確實執行 mkbundle_respects_cargo_target_dir_override："
        f"stdout={result.stdout}\nstderr={result.stderr}"
    )


def _build_bundle(out: Path, version_override: str | None = None) -> Path:
    """以 `mkbundle.sh --dev` 建立指定目錄的新 bundle；失敗以 AssertionError 呈現（含 stderr）。"""
    _require_cargo()
    args = [str(MKBUNDLE), "--dev", "--out", str(out)]
    if version_override is not None:
        args += ["--version-override", version_override]
    res = subprocess.run(
        args,
        capture_output=True,
        text=True,
        timeout=900,
        cwd=str(REPO),
        check=False,
    )
    assert res.returncode == 0, (
        f"mkbundle.sh {' '.join(args[1:])} 失敗（rc={res.returncode}）：{res.stderr.strip()}"
    )
    return out


def _vdir(out: Path, version: str = VERSION) -> Path:
    return out / "versions" / version


def _full_listing(root: Path) -> dict[str, str]:
    """相對路徑 → 內容 sha256（含 __pycache__ 與 *.pyc；symlink 記為 `symlink:<目標>`；目錄不列）。"""
    listing: dict[str, str] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        for name in dirnames + filenames:
            p = Path(dirpath) / name
            rel = p.relative_to(root).as_posix()
            if p.is_symlink():
                listing[rel] = "symlink:" + os.readlink(p)
            elif p.is_file():
                listing[rel] = _sha256(p)
    return listing


def _is_bytecode(rel: str) -> bool:
    return "__pycache__" in rel.split("/") or rel.endswith(".pyc")


def _tree_sha256_stdlib(root: Path, subtree: str | None = None) -> str:
    """與 `sw_core.release_manifest.tree_sha256` 同演算法（規格 §9.5）：排除 __pycache__ 與 *.pyc；
    relpath 以 `/` 分隔、相對於 root、依 UTF-8 位元組序；每列 `<relpath>\\0<sha256>\\n` 的 sha256。"""
    base = root / subtree if subtree else root
    rows: list[tuple[str, str]] = []
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
        for name in filenames:
            if name.endswith(".pyc"):
                continue
            p = Path(dirpath) / name
            rows.append((p.relative_to(root).as_posix(), _sha256(p)))
    rows.sort(key=lambda kv: kv[0].encode("utf-8"))
    body = "".join(f"{rel}\0{digest}\n" for rel, digest in rows)
    return hashlib.sha256(body.encode("utf-8")).hexdigest()


def _harness_env(tmp: Path) -> dict[str, str]:
    harness_dir = str(REPO / "tests" / "contract_blackbox")
    if harness_dir not in sys.path:
        sys.path.insert(0, harness_dir)
    from bb_harness import isolated_env

    env = isolated_env(tmp)
    # 本檔要觀察 entry 的 `-B` 是否生效；不能由測試環境的 PYTHONDONTWRITEBYTECODE 代勞。
    env.pop("PYTHONDONTWRITEBYTECODE", None)
    return env


def _send_rpc(endpoint: str, method: str, params: dict):
    harness_dir = str(REPO / "tests" / "contract_blackbox")
    if harness_dir not in sys.path:
        sys.path.insert(0, harness_dir)
    from bb_daemon import _send_rpc as send

    return send(endpoint, method, params, timeout_s=1.0)


def _wait_ready(endpoint: str, proc: subprocess.Popen, timeout_s: float = 30.0) -> dict:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise AssertionError(f"daemon 提早結束 rc={proc.returncode}")
        res = _send_rpc(endpoint, "health.ping", {})
        if res and res.get("ok") is True:
            return res
        time.sleep(0.2)
    raise AssertionError(f"health.ping 於 {timeout_s} s 內未回 ok：{endpoint}")


def _count_procs_with(token: str) -> int:
    count = 0
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            raw = Path("/proc", entry, "cmdline").read_bytes()
        except OSError:
            continue
        if token.encode("utf-8") in raw:
            count += 1
    return count


def _run_daemon_session(bundle_root: Path, env: dict, work: Path) -> None:
    """以 `bin/serialwrapd`（launcher）啟動 daemon，經 Rust CLI 委派一次 `session list`，最後 `daemon stop`。"""
    launcher = bundle_root / "bin" / "serialwrapd"
    assert launcher.is_file(), f"bin/serialwrapd（Stage 1 launcher）缺失：{launcher}"
    work.mkdir(parents=True, exist_ok=True)
    sockdir = Path(tempfile.mkdtemp(prefix="swd-", dir=tempfile.gettempdir()))
    proc: subprocess.Popen | None = None
    try:
        sock = sockdir / "s"
        with open(work / "daemon.log", "w", encoding="utf-8") as log:
            proc = subprocess.Popen(
                [
                    str(launcher),
                    "--socket", str(sock),
                    "--lock", str(sockdir / "l"),
                    "--profile-dir", str(work / "profiles"),
                ],
                env=env,
                cwd=str(work),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            _wait_ready(str(sock), proc)
            cli_env = dict(env, SERIALWRAP_ENDPOINT=str(sock))
            listed = subprocess.run(
                [str(bundle_root / "bin" / "serialwrap"), "session", "list"],
                env=cli_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            assert listed.returncode == 0, f"委派命令 session list 失敗：{listed.stderr.strip()}"
            assert listed.stderr == "", f"session list 不應出現錯誤的版本警告：{listed.stderr!r}"
            stopped = subprocess.run(
                [str(bundle_root / "bin" / "serialwrap"), "daemon", "stop"],
                env=cli_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            assert stopped.returncode == 0, f"daemon stop 失敗：{stopped.stderr.strip()}"
            proc.wait(timeout=20)
    finally:
        if proc is not None and proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
        shutil.rmtree(sockdir, ignore_errors=True)


def test_bundle_python_run_leaves_tree_unchanged(tmp_path):
    out = _build_bundle(tmp_path / "bundle dir")
    vdir = _vdir(out)
    symlinks = sorted(p.relative_to(vdir).as_posix() for p in vdir.rglob("*") if p.is_symlink())
    assert not symlinks, f"自含式 bundle 不得含 symlink（bundle 指紋對 symlink 一律拒絕）：{symlinks}"

    env = _harness_env(tmp_path / "iso")
    before = _full_listing(vdir)
    before_tree = _tree_sha256_stdlib(vdir)
    _run_daemon_session(out, env, tmp_path / "main")
    after = _full_listing(vdir)

    new_bytecode = sorted(k for k in set(after) - set(before) if _is_bytecode(k))
    assert not new_bytecode, f"啟動並執行 Python daemon 後不得新增位元組碼（entry 缺 -B）：{new_bytecode[:10]}"
    changed = sorted(k for k in before if after.get(k) != before[k])
    assert not changed, f"執行後既有檔案內容不得改變：{changed[:10]}"
    assert _tree_sha256_stdlib(vdir) == before_tree, "執行後 bundle_tree_sha256 不得改變"

    # 對照組：複本 bundle 的 daemon entry 去掉 -B，同一流程必須產生位元組碼，證明上方檢測有效。
    ctrl = tmp_path / "control bundle"
    shutil.copytree(out, ctrl, symlinks=True)
    ctrl_manifest = _vdir(ctrl) / "release-manifest.json"
    ctrl_doc = json.loads(ctrl_manifest.read_text(encoding="utf-8"))
    ctrl_doc["components"]["daemon"]["entry"] = [
        item for item in ctrl_doc["components"]["daemon"]["entry"] if item != "-B"
    ]
    ctrl_manifest.write_text(json.dumps(ctrl_doc, ensure_ascii=False, sort_keys=True), encoding="utf-8")
    ctrl_before = _full_listing(_vdir(ctrl))
    _run_daemon_session(ctrl, env, tmp_path / "control")
    ctrl_after = _full_listing(_vdir(ctrl))
    ctrl_new = [k for k in set(ctrl_after) - set(ctrl_before) if _is_bytecode(k)]
    assert ctrl_new, "對照組（entry 無 -B）未產生位元組碼：上方檢測無法證明有效"


def test_bundle_py_is_self_contained(tmp_path):
    out = _build_bundle(tmp_path / "bundle dir")
    py_dir = _vdir(out) / "py"
    pths = sorted(p.relative_to(py_dir).as_posix() for p in py_dir.rglob("*.pth"))
    assert not pths, f"自含式 bundle 的 py/ 不得含 .pth（指向 repo）：{pths}"

    py = py_dir / "bin" / "python3"
    assert not py.is_symlink(), "py/bin/python3 必須為一般檔（v053 起為啟動檔）"
    r = subprocess.run(
        [str(py), "-I", "-c", "import sw_core, os; print(os.path.dirname(os.path.abspath(sw_core.__file__)))"],
        capture_output=True,
        text=True,
        cwd=str(tmp_path),
        check=False,
    )
    assert r.returncode == 0, r.stderr
    loaded = Path(r.stdout.strip()).resolve()
    assert loaded.is_relative_to(py_dir.resolve()), f"sw_core 必須由 bundle 內的 py/ 提供，實際載入 {loaded}"
    assert loaded.name == "sw_core" and loaded.parent.name == "site-packages", (
        f"隔離模式實際載入的 sw_core 應位於 bundle site-packages：{loaded}"
    )
    manifest = _manifest(out)
    package_hash = manifest["components"]["daemon"]["package"]["tree_sha256"]
    assert _tree_sha256_stdlib(loaded.parent, "sw_core") == package_hash, (
        "實際匯入的 site-packages/sw_core 必須與 manifest 套件樹指紋相同"
    )


def test_bundle_two_versions_have_distinct_tree_sha256(tmp_path):
    # 0.4.1 為前一個正式版；第二個 bundle 使用目前的 VERSION。
    versions = ("0.4.1", VERSION)
    fingerprints: dict[str, str] = {}
    for version in versions:
        out = _build_bundle(tmp_path / f"bundle-{version}", version_override=version)
        vdir = _vdir(out, version)

        cli = subprocess.run(
            [str(out / "bin" / "serialwrap"), "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        assert cli.returncode == 0 and cli.stdout.strip() == _expected_python_version(version), cli.stderr

        py = subprocess.run(
            [str(vdir / "py" / "bin" / "python3"), "-I", "-m", "sw_core.cli", "--version"],
            capture_output=True,
            text=True,
            cwd=str(tmp_path),
            check=False,
        )
        assert py.returncode == 0 and py.stdout.strip() == _expected_python_version(version), py.stderr

        m = json.loads((vdir / "release-manifest.json").read_text(encoding="utf-8"))
        assert m["bundle_version"] == version
        assert m["pairing"] == {"rule": "exact", "cli_version": version, "daemon_version": version}
        fingerprints[version] = _tree_sha256_stdlib(vdir)
        if version == "0.4.1":
            _run_daemon_session(out, _harness_env(tmp_path / "override-iso"), tmp_path / "override-daemon")

    assert fingerprints["0.4.1"] != fingerprints[VERSION], "不同版本的 bundle_tree_sha256 必須不同"


def test_bundle_carries_the_license_list(bundle):
    """版本根的授權清單就是 repo 提交、建包時核對過的那一份（v053 M7）。"""
    shipped = _vdir(bundle.out()) / LICENSE_FILE
    assert shipped.read_bytes() == (LICENSE_LISTS / "THIRD-PARTY-LICENSES-linux.txt").read_bytes()


def test_bundle_daemon_components_and_sha256sums(bundle):
    out = bundle.out()
    vdir = _vdir(out)
    d = _manifest(out)["components"]["daemon"]
    assert d["implementation"] == "python"
    assert d["version"] == VERSION
    assert d["entry"] == ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"]
    assert d["launcher"]["path"] == "bin/serialwrapd"
    assert d["launcher"]["sha256"] == _sha256(vdir / "bin" / "serialwrapd")
    assert d["runtime"]["path"] == "py/bin/python3"
    assert d["runtime"]["sha256"] == _sha256(vdir / "py" / "bin" / "python3")
    assert d["runtime"]["python_version"] == _meta_python_version()
    assert d["package"]["name"] == "serialwrap"
    assert d["package"]["version"] == VERSION
    assert d["package"]["tree_sha256"] == _tree_sha256_stdlib(vdir / "py", "sw_core")

    sums = vdir / "SHA256SUMS"
    assert sums.is_file(), f"缺少 SHA256SUMS：{sums}"
    listed: list[str] = []
    for line in sums.read_text(encoding="utf-8").splitlines():
        digest, sep, rel = line.partition("  ")
        assert sep and len(digest) == 64, f"SHA256SUMS 列格式須為 `<sha256>  <relpath>`：{line!r}"
        assert _sha256(vdir / rel) == digest, f"SHA256SUMS 與實際檔案不符：{rel}"
        listed.append(rel)
    assert listed == sorted(listed), "SHA256SUMS 必須依 relpath 排序"
    deployed = {
        p.relative_to(vdir).as_posix()
        for p in vdir.rglob("*")
        if p.is_file() and p.name not in ("SHA256SUMS", "release-manifest.json")
    }
    missing = sorted(deployed - set(listed))
    assert not missing, f"SHA256SUMS 漏列部署檔：{missing[:10]}"


def _build_layout(out: Path, *, sentinel: bool) -> None:
    """以 `mkbundle.sh --dev`（可選 `--delegate-sentinel`）建立或重建 `out`；失敗以 AssertionError 呈現（含 stderr）。"""
    _require_cargo()
    args = [str(MKBUNDLE), "--dev"]
    if sentinel:
        args.append("--delegate-sentinel")
    args += ["--out", str(out)]
    res = subprocess.run(args, capture_output=True, text=True, timeout=900, cwd=str(REPO), check=False)
    assert res.returncode == 0, f"mkbundle.sh {' '.join(args[1:])} 失敗（rc={res.returncode}）：{res.stderr.strip()}"


def test_refuses_nonempty_out_not_created_by_mkbundle(tmp_path):
    """非空且非 mkbundle 建立的目錄：exit 2、不寫入任何檔案（於 cargo 建置前即拒絕，不需 cargo）。"""
    out = tmp_path / "foreign"
    out.mkdir()
    notes = out / "operator-notes.txt"
    notes.write_text("keep", encoding="utf-8")
    res = subprocess.run(
        [str(MKBUNDLE), "--dev", "--out", str(out)],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert res.returncode == 2, res.stderr
    assert "拒絕" in res.stderr
    assert sorted(p.name for p in out.iterdir()) == ["operator-notes.txt"]
    assert notes.read_text(encoding="utf-8") == "keep"


def test_refuses_legacy_layout_without_owner_marker(tmp_path):
    """無 owner marker 的舊版 sentinel 頂層 manifest 同樣視為非 mkbundle 建立：拒絕並原樣保留。"""
    out = tmp_path / "legacy"
    out.mkdir()
    stale = out / "release-manifest.json"
    stale.write_text("{}", encoding="utf-8")
    res = subprocess.run(
        [str(MKBUNDLE), "--dev", "--out", str(out)],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert res.returncode == 2, res.stderr
    assert stale.read_text(encoding="utf-8") == "{}"
    assert not (out / ".mkbundle-owner").exists()


def test_refuses_out_path_that_is_a_regular_file(tmp_path):
    target = tmp_path / "not-a-dir"
    target.write_text("x", encoding="utf-8")
    res = subprocess.run(
        [str(MKBUNDLE), "--dev", "--out", str(target)],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert res.returncode == 2, res.stderr
    assert target.read_text(encoding="utf-8") == "x"


def test_sentinel_then_dev_into_same_out_leaves_single_layout(tmp_path):
    """sentinel 與 dev 建到同一目錄：第二次建置須整個重建，最終只剩單一佈局（不殘留頂層 manifest／py／前次檔案）。"""
    out = tmp_path / "shared out"
    _build_layout(out, sentinel=True)
    assert (out / "release-manifest.json").is_file(), "前置條件：sentinel 佈局應寫入頂層 manifest"
    stale = out / "stale-from-sentinel.txt"
    stale.write_text("stale", encoding="utf-8")

    _build_layout(out, sentinel=False)

    assert not stale.exists(), "mkbundle 自有目錄須整個重建，不得保留前次檔案"
    assert not (out / "release-manifest.json").exists(), "dev 建置後殘留 sentinel 頂層 manifest（bundle 定位會取到過期清單）"
    assert not (out / "py").exists(), "dev 建置後殘留 sentinel 的頂層 py/"
    assert (out / "versions" / VERSION / "release-manifest.json").is_file()
    assert (out / "bin" / "serialwrap").is_symlink()
    assert sorted(p.name for p in (out / "versions").iterdir()) == [VERSION]

    _build_layout(out, sentinel=True)

    assert not (out / "versions").exists(), "sentinel 建置後殘留 dev 的 versions/"
    manifest = json.loads((out / "release-manifest.json").read_text(encoding="utf-8"))
    assert manifest["stage"] == "rust-1b-dev"


def test_bundle_launcher_starts_python_daemon(bundle, tmp_path):
    out = bundle.out()
    launcher = out / "bin" / "serialwrapd"
    assert launcher.is_file(), f"bin/serialwrapd（Stage 1 launcher）缺失：{launcher}"
    env = _harness_env(tmp_path / "iso")
    sockdir = Path(tempfile.mkdtemp(prefix="swl-", dir=tempfile.gettempdir()))
    proc: subprocess.Popen | None = None
    try:
        sock = sockdir / "s"
        with open(tmp_path / "daemon.log", "w", encoding="utf-8") as log:
            proc = subprocess.Popen(
                [
                    str(launcher),
                    "--socket", str(sock),
                    "--lock", str(sockdir / "l"),
                    "--profile-dir", str(tmp_path / "profiles"),
                ],
                env=env,
                cwd=str(tmp_path),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            ping = _wait_ready(str(sock), proc)
            assert ping.get("ok") is True
            instances = _count_procs_with(str(sock))
            assert instances == 1, (
                f"launcher 應以 execve 取代自身，socket {sock} 只能對應 1 個 daemon 行程"
                f"（multi_open 規則 2；實際 {instances}）"
            )
            _send_rpc(str(sock), "daemon.stop", {})
            proc.wait(timeout=20)
    finally:
        if proc is not None and proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
        shutil.rmtree(sockdir, ignore_errors=True)


_CHECKSUM_EXEMPT = frozenset({"release-manifest.json", "SHA256SUMS"})


def _assert_sha256sums_lists_every_file(root: Path) -> None:
    """除 release-manifest.json 與 SHA256SUMS 外，`root` 下每個一般檔都必須有 checksum 列且數值相符。

    與 Rust 端 `verify_bundle`（crates/sw-cli/src/install_layout.rs）採同一不變量：缺列即
    CHECKSUM_VERIFY_FAILED（`sha256:<檔名> missing`）。`.mkbundle-owner` 於 sentinel 扁平佈局落在根目錄，
    不得以排除清單豁免。
    """
    sums = root / "SHA256SUMS"
    assert sums.is_file(), f"缺少 SHA256SUMS：{sums}"
    listed: dict[str, str] = {}
    for line in sums.read_text(encoding="utf-8").splitlines():
        digest, sep, rel = line.partition("  ")
        assert sep and len(digest) == 64, f"SHA256SUMS 列格式須為 `<sha256>  <relpath>`：{line!r}"
        listed[rel] = digest
    actual = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
    unlisted = sorted(actual - set(listed) - _CHECKSUM_EXEMPT)
    assert not unlisted, f"SHA256SUMS 漏列檔案（Rust 驗證器將回 CHECKSUM_VERIFY_FAILED）：{unlisted[:10]}"
    stale = sorted(set(listed) - actual)
    assert not stale, f"SHA256SUMS 列出不存在的檔案：{stale[:10]}"
    mismatched = sorted(rel for rel, digest in listed.items() if _sha256(root / rel) != digest)
    assert not mismatched, f"SHA256SUMS 與實際檔案不符：{mismatched[:10]}"


def test_sha256sums_lists_every_file_dev(bundle):
    _assert_sha256sums_lists_every_file(_vdir(bundle.out()))


def test_sha256sums_lists_every_file_sentinel(sentinel_bundle):
    out = sentinel_bundle.out()
    assert (out / ".mkbundle-owner").is_file(), "前置條件：sentinel 扁平佈局的 owner marker 應位於根目錄"
    _assert_sha256sums_lists_every_file(out)


def _isolated_pidns_prefix() -> list[str]:
    """`setup` 的 safety check 以 `/proc` 掃描 serialwrapd；無 `--socket` 的宿主生產 daemon 會被視為占用（DEVICE_STILL_HELD）。

    本測試只驗證 bundle 的組裝與 setup 本身，故與 contract_blackbox 的 `pidns_rig` 採同一隔離手段：
    以非特權 user+pid+mount namespace 執行，宿主行程不可見。能力不足時 skip（絕不 PASS）。
    """
    harness_dir = str(REPO / "tests" / "contract_blackbox")
    if harness_dir not in sys.path:
        sys.path.insert(0, harness_dir)
    from bb_l15 import unshare_pidns_argv

    prefix = unshare_pidns_argv()
    if prefix is None:
        pytest.skip("無法以非特權 unshare 建立 pid namespace（環境能力不足，非 PASS）")
    return prefix


def test_setup_on_demand_from_sentinel_bundle_isolated_home(sentinel_bundle, tmp_path):
    out = sentinel_bundle.out()
    env = _harness_env(tmp_path / "iso")
    res = subprocess.run(
        [*_isolated_pidns_prefix(), str(out / "bin" / "serialwrap"), "setup", "--on-demand"],
        env=env,
        capture_output=True,
        text=True,
        timeout=180,
        check=False,
    )
    assert res.returncode == 0, (
        f"sentinel bundle 的 setup --on-demand 失敗（rc={res.returncode}）：{res.stdout}{res.stderr}"
    )
    assert (Path(env["SERIALWRAP_CONFIG_DIR"]) / "config.yaml").is_file()


# ---------------------------------------------------------------- v053 E3：py/ 瘦身與可重現


LAUNCHER_SRC = REPO / "scripts" / "rust" / "bundle-python3-launcher"


def test_v053_dev_bundle_runtime_is_launcher_without_pip_or_copies(bundle):
    """P1／P2／YD3：py/bin 只有啟動檔；沒有 pip、直譯器複本；只有 yaml 可附編譯檔，且列入 SHA256SUMS。"""
    out = bundle.out()
    py_dir = _vdir(out) / "py"
    assert sorted(os.listdir(py_dir / "bin")) == ["python3"]
    assert (py_dir / "bin" / "python3").read_bytes() == LAUNCHER_SRC.read_bytes()
    rels = [p.relative_to(py_dir).as_posix() for p in py_dir.rglob("*")]
    assert not [rel for rel in rels if any(part == "pip" or part.startswith("pip-") for part in rel.split("/"))]
    bytecode = [rel for rel in rels if _is_bytecode(rel)]
    assert bytecode and all(rel.startswith("lib/python3.12/site-packages/yaml/") for rel in bytecode)
    sums = (_vdir(out) / "SHA256SUMS").read_text(encoding="utf-8")
    for rel in bytecode:
        path = py_dir / rel
        if path.is_file():
            assert f"{_sha256(path)}  py/{rel}" in sums
    assert (py_dir / "sw_core").is_dir() and (py_dir / "lib" / "python3.12" / "site-packages" / "sw_core").is_dir()
    runtime = _manifest(out)["components"]["daemon"]["runtime"]
    assert runtime == {
        "path": "py/bin/python3",
        "python_version": _meta_python_version(),
        "sha256": _sha256(LAUNCHER_SRC),
    }


def test_v053_manifest_created_at_is_head_commit_time(bundle):
    """P7：created_at 取 HEAD commit 時間（UTC），同一組執行檔重組不因建置時刻而改變 manifest。"""
    out = bundle.out()
    epoch = subprocess.run(["git", "-C", str(REPO), "log", "-1", "--format=%ct", "HEAD"],
                           capture_output=True, text=True, check=True).stdout.strip()
    import datetime

    expected = datetime.datetime.fromtimestamp(int(epoch), datetime.timezone.utc).isoformat(timespec="seconds")
    assert _manifest(out)["created_at"] == expected.replace("+00:00", "Z")


def test_v053_rebuilding_bundle_from_same_binaries_is_identical(bundle, tmp_path):
    """P7：同一組已建好的執行檔再組一次 bundle，版本根的內容清單與雜湊（含 manifest）完全相同。"""
    first = bundle.out()
    second = _build_bundle(tmp_path / "second bundle")
    assert _full_listing(_vdir(first)) == _full_listing(_vdir(second))
