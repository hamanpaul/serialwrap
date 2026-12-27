"""v053 E3 安裝包瘦身（rulings v053「安裝包瘦身（E3）」P1～P8）的紅燈測試。

- P1：``py/bin/python3`` 改為內容固定的啟動檔（``scripts/rust/bundle-python3-launcher``），執行主機的
  ``/usr/bin/python3.12``。``sys.*``、``-I -B``、PyYAML（含 C 擴充）、結束碼與 SIGTERM／SIGINT 必須與 0.5.2 的
  直譯器複本相同；對照組以 0.5.2 的建法（``python3.12 -m venv --copies --without-pip``）在同一主機現場建立。
  主機沒有 Python 3.12 時，stderr 印一行可照做的說明並回非 0。
- P2：``py/`` 不含 pip、不含 ``python``／``python3.12`` 複本；YD3 僅允許 yaml 的 unchecked-hash 編譯檔，兩份 ``sw_core`` 都保留。
- P3：Stage 3 身分核對（``tools/stage3``）在啟動檔之後仍判對；判不了的一律視為未知，不誤判成本安裝。
- P5：Windows zip 根目錄 ``bin\\`` 仍有工具在讀，依條件句保留（回報用的對照格）。
- P7：同一份輸入組兩次 ``py/``，內容清單與雜湊相同。

py/ 由 ``scripts/rust/bundle_python_runtime.py`` 組裝（mkbundle.sh 也呼叫它）；以執行 pytest 的 Python 3.12 執行，
PyYAML 取自該直譯器（與 mkbundle 取 PATH 上 python3 的 PyYAML 相同）。
"""
from __future__ import annotations

import hashlib
import importlib
import importlib.util
import json
import marshal
import os
import shutil
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

pytestmark = [pytest.mark.posix_only]

ROOT = Path(__file__).resolve().parents[1]
LAUNCHER_SRC = ROOT / "scripts" / "rust" / "bundle-python3-launcher"
RUNTIME_TOOL = ROOT / "scripts" / "rust" / "bundle_python_runtime.py"
HOST_PY = "/usr/bin/python3.12"
VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
SITE_REL = "lib/python3.12/site-packages"


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _require_host_python() -> None:
    if not os.access(HOST_PY, os.X_OK):
        pytest.skip(f"cap_missing:python3.12：主機沒有 {HOST_PY}（證據不足，非 PASS）")
    if sys.version_info[:2] != (3, 12):
        pytest.skip("cap_missing:python3.12：pytest 不是以 Python 3.12 執行，無法取得同 ABI 的 PyYAML（證據不足，非 PASS）")


def _build_launcher_py(dest: Path) -> Path:
    """以正式組裝工具建立啟動檔版 py/。"""
    _require_host_python()
    result = subprocess.run(
        [sys.executable, str(RUNTIME_TOOL), "--py-dir", str(dest), "--repo", str(ROOT), "--version", VERSION],
        capture_output=True, text=True, timeout=300, check=False,
    )
    assert result.returncode == 0, f"bundle_python_runtime.py 失敗：{result.stderr}"
    return dest


def _build_copy_py(dest: Path, launcher_py: Path) -> Path:
    """0.5.2 的建法（venv --copies、無 pip）＋與啟動檔版相同的 site 內容，作為同一主機的對照組。"""
    _require_host_python()
    made = subprocess.run([HOST_PY, "-m", "venv", "--copies", "--without-pip", str(dest)],
                          capture_output=True, text=True, timeout=120, check=False)
    if made.returncode != 0:
        pytest.skip(f"cap_missing:venv：{HOST_PY} -m venv 失敗（證據不足，非 PASS）：{made.stderr.strip()}")
    if (dest / "lib64").is_symlink():
        (dest / "lib64").unlink()
    site = dest / SITE_REL
    for entry in (launcher_py / SITE_REL).iterdir():
        target = site / entry.name
        if entry.is_dir():
            shutil.copytree(entry, target)
        else:
            shutil.copy2(entry, target)
    shutil.copytree(launcher_py / "sw_core", dest / "sw_core")
    shutil.copy2(launcher_py / "serialwrapd.py", dest / "serialwrapd.py")
    shutil.copy2(launcher_py / "VERSION", dest / "VERSION")
    return dest


@pytest.fixture(scope="module")
def pair(tmp_path_factory) -> tuple[Path, Path]:
    """（啟動檔版 py/，0.5.2 形狀的複本版 py/）。"""
    base = tmp_path_factory.mktemp("v053-py", numbered=True)
    launcher = _build_launcher_py(base / "launcher" / "py")
    copied = _build_copy_py(base / "copy" / "py", launcher)
    return launcher, copied


def _env(**extra: str) -> dict[str, str]:
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": os.environ.get("HOME", "/nonexistent")}
    env.update(extra)
    return env


def _norm(text: str, py: Path) -> str:
    return text.replace(str(py), "<PY>")


SYS_PROBE = r"""
import json, platform, sys, sysconfig
import sw_core, yaml
print(json.dumps({
    "prefix": sys.prefix, "exec_prefix": sys.exec_prefix,
    "base_prefix": sys.base_prefix, "base_exec_prefix": sys.base_exec_prefix,
    "executable": sys.executable, "_base_executable": getattr(sys, "_base_executable", None),
    "flags": [sys.flags.isolated, sys.flags.no_user_site, sys.flags.ignore_environment,
              sys.flags.dont_write_bytecode, sys.flags.safe_path],
    "path": sys.path, "orig_argv": sys.orig_argv[:3], "argv0": sys.argv[0],
    "version": platform.python_version(), "purelib": sysconfig.get_path("purelib"),
    "yaml": yaml.__file__, "libyaml": yaml.__with_libyaml__, "sw_core": sw_core.__file__,
}, sort_keys=True))
"""


@pytest.mark.process_rpc
def test_p1_launcher_sys_fields_match_copied_runtime(pair):
    """P1：sys.prefix／executable／path、-I -B 旗標、PyYAML（含 C 擴充）來源與 0.5.2 複本相同。"""
    launcher, copied = pair
    hostile = _env(PYTHONPATH="/bogus-pythonpath", PYTHONSTARTUP="/bogus-startup.py", PYTHONHOME="/bogus-home")
    seen: dict[str, Any] = {}
    for label, py in (("launcher", launcher), ("copy", copied)):
        result = subprocess.run([str(py / "bin" / "python3"), "-I", "-B", "-c", SYS_PROBE],
                                capture_output=True, text=True, env=hostile, timeout=60, check=False)
        assert result.returncode == 0, f"{label}: {result.stderr}"
        seen[label] = json.loads(_norm(result.stdout, py))
    assert seen["launcher"] == seen["copy"]
    probe = seen["launcher"]
    assert probe["prefix"] == "<PY>" and probe["executable"] == "<PY>/bin/python3"
    assert probe["flags"] == [1, 1, 1, 1, True]
    assert probe["yaml"].startswith(f"<PY>/{SITE_REL}/yaml/") and probe["libyaml"] is True
    assert probe["sw_core"] == f"<PY>/{SITE_REL}/sw_core/__init__.py"
    assert "/bogus-pythonpath" not in probe["path"]


@pytest.mark.process_rpc
@pytest.mark.parametrize("script", [
    "pass",
    "raise SystemExit(7)",
    "raise SystemExit('boom')",
    "1/0",
    "import os; os._exit(3)",
    "import sys; sys.stdout.write('ok'); sys.exit(0)",
])
def test_p1_launcher_exit_codes_match_copied_runtime(pair, script):
    """P1：結束碼、stdout、stderr 與 0.5.2 複本相同（含未捕捉例外的 traceback）。"""
    launcher, copied = pair
    seen = {}
    for label, py in (("launcher", launcher), ("copy", copied)):
        result = subprocess.run([str(py / "bin" / "python3"), "-I", "-B", "-c", script],
                                capture_output=True, text=True, env=_env(), timeout=60, check=False)
        seen[label] = (result.returncode, _norm(result.stdout, py), _norm(result.stderr, py))
    assert seen["launcher"] == seen["copy"]


@pytest.mark.process_rpc
def test_p1_launcher_missing_script_message_matches_copied_runtime(pair, tmp_path):
    """P1：找不到 script 時，訊息中的程式名稱（argv[0]）與 0.5.2 複本相同。"""
    launcher, copied = pair
    seen = {}
    for label, py in (("launcher", launcher), ("copy", copied)):
        result = subprocess.run([str(py / "bin" / "python3"), "-I", "-B", str(tmp_path / "missing.py")],
                                capture_output=True, text=True, env=_env(), timeout=60, check=False)
        seen[label] = (result.returncode, _norm(result.stderr, py))
    assert seen["launcher"] == seen["copy"]
    assert seen["launcher"][0] == 2 and seen["launcher"][1].startswith("<PY>/bin/python3: can't open file")


SIGNAL_CHILD = """
import signal, sys, time
if sys.argv[1] == "handler":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(5))
print("ready", flush=True)
time.sleep(60)
"""


def _signal_run(py: Path, mode: str, sig: int) -> tuple[int, str, str]:
    child = subprocess.Popen([str(py / "bin" / "python3"), "-I", "-B", "-c", SIGNAL_CHILD, mode],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=_env())
    try:
        assert child.stdout is not None and child.stdout.readline().strip() == "ready"
        image = os.path.realpath(f"/proc/{child.pid}/exe")
        child.send_signal(sig)
        _, stderr = child.communicate(timeout=30)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
    last = stderr.strip().splitlines()[-1] if stderr.strip() else ""
    return child.returncode, last, image


@pytest.mark.process_rpc
@pytest.mark.parametrize(("mode", "sig"), [
    ("default", signal.SIGTERM),
    ("default", signal.SIGINT),
    ("handler", signal.SIGTERM),
])
def test_p1_launcher_signals_match_copied_runtime(pair, mode, sig):
    """P1：SIGTERM／SIGINT 直接送達 Python（exec 取代 bash，pid 不變），結束方式與 0.5.2 複本相同。"""
    launcher, copied = pair
    rc_l, last_l, image_l = _signal_run(launcher, mode, sig)
    rc_c, last_c, image_c = _signal_run(copied, mode, sig)
    assert (rc_l, last_l) == (rc_c, last_c)
    expected = {("default", signal.SIGTERM): -signal.SIGTERM, ("default", signal.SIGINT): -signal.SIGINT,
                ("handler", signal.SIGTERM): 5}[(mode, sig)]
    assert rc_l == expected
    # 啟動檔版的行程映像是主機直譯器（exec 之後沒有 bash 夾在中間）；複本版是 bundle 內的複本。
    assert image_l == os.path.realpath(HOST_PY)
    assert image_c == str(copied / "bin" / "python3")


@pytest.mark.process_rpc
def test_p1_launcher_ignores_bash_startup_environment(pair, tmp_path):
    """P1：啟動檔不執行 BASH_ENV、不繼承環境中的 shell 函式（``bash -p``）。"""
    launcher, _ = pair
    marker = tmp_path / "bash-env-ran"
    hook = tmp_path / "hook.sh"
    hook.write_text(f"touch {marker}\n", encoding="utf-8")
    env = _env(BASH_ENV=str(hook), ENV=str(hook))
    env["BASH_FUNC_exec%%"] = "() { echo hijacked; }"
    result = subprocess.run([str(launcher / "bin" / "python3"), "-I", "-B", "-c", "print('ok')"],
                            capture_output=True, text=True, env=env, timeout=60, check=False)
    assert result.returncode == 0, result.stderr
    assert result.stdout == "ok\n"
    assert not marker.exists(), "啟動檔不得執行 BASH_ENV"


def _hide_python312_prefix() -> list[str]:
    """以 user＋mount namespace 把 /usr/bin/python3.12 遮成不可執行；環境不支援時 skip（不得當 PASS）。"""
    unshare = shutil.which("unshare")
    if unshare is None:
        pytest.skip("cap_missing:unshare：主機沒有 unshare（證據不足，非 PASS）")
    probe = subprocess.run(
        [unshare, "-Urm", "sh", "-c", f"mount --bind /dev/null {HOST_PY} && ! test -x {HOST_PY}"],
        capture_output=True, text=True, timeout=30, check=False)
    if probe.returncode != 0:
        pytest.skip(f"cap_missing:userns：無法在 namespace 內遮蔽 {HOST_PY}（證據不足，非 PASS）：{probe.stderr.strip()}")
    return [unshare, "-Urm", "sh", "-c", f'mount --bind /dev/null {HOST_PY} && exec "$0" "$@"']


@pytest.mark.process_rpc
def test_p1_launcher_without_python312_prints_one_actionable_line(pair):
    """P1：主機沒有 Python 3.12 時，stderr 只有一行可照做的說明，且結束碼非 0。"""
    launcher, _ = pair
    prefix = _hide_python312_prefix()
    result = subprocess.run([*prefix, str(launcher / "bin" / "python3"), "-I", "-B", "-c", "print('ran')"],
                            capture_output=True, text=True, env=_env(), timeout=60, check=False)
    assert result.returncode != 0
    assert result.stdout == ""
    lines = result.stderr.splitlines()
    assert len(lines) == 1, result.stderr
    assert HOST_PY in lines[0] and "apt install python3.12" in lines[0]


@pytest.mark.memory_only
def test_p1_launcher_bytes_are_fixed_and_bound_to_stage3_constants(tmp_path):
    """P1：啟動檔內容固定；Stage 3 身分核對用的常數與檔案位元組綁定。"""
    data = LAUNCHER_SRC.read_bytes()
    assert data.startswith(b"#!/bin/bash -p\n")
    assert b'exec -a "$0" /usr/bin/python3.12 "$@"\n' in data
    assert stat.S_IMODE(LAUNCHER_SRC.stat().st_mode) & 0o111, "啟動檔來源必須可執行"
    constants = importlib.import_module("tools.stage3.python_launcher")
    assert constants.LAUNCHER_INTERPRETER == HOST_PY
    assert constants.LAUNCHER_SHA256 == hashlib.sha256(data).hexdigest()


@pytest.mark.process_rpc
def test_p1_assembled_runtime_is_the_launcher(pair):
    launcher, _ = pair
    runtime = launcher / "bin" / "python3"
    assert not runtime.is_symlink() and runtime.is_file()
    assert runtime.read_bytes() == LAUNCHER_SRC.read_bytes()
    assert stat.S_IMODE(runtime.stat().st_mode) == 0o755


def _walk(root: Path) -> list[Path]:
    return sorted(root.rglob("*"), key=lambda path: path.relative_to(root).as_posix())


def _tree(root: Path) -> dict[str, tuple[str, int]]:
    """相對路徑 → （內容 sha256 或型別, 權限位元）。"""
    listing: dict[str, tuple[str, int]] = {}
    for path in _walk(root):
        rel = path.relative_to(root).as_posix()
        mode = stat.S_IMODE(path.lstat().st_mode)
        if path.is_symlink():
            listing[rel] = ("symlink:" + os.readlink(path), mode)
        elif path.is_dir():
            listing[rel] = ("dir", mode)
        else:
            listing[rel] = (_sha256(path), mode)
    return listing


def _repo_sw_core() -> dict[str, str]:
    files = {}
    for path in _walk(ROOT / "sw_core"):
        rel = path.relative_to(ROOT / "sw_core").as_posix()
        if path.is_file() and "__pycache__" not in rel.split("/") and not rel.endswith(".pyc"):
            files[rel] = _sha256(path)
    return files


@pytest.mark.process_rpc
def test_p2_runtime_has_no_pip_interpreter_copies_or_bytecode(pair):
    """P2／YD3：沒有 pip、直譯器複本；yaml 以外沒有編譯檔，兩份 sw_core 都與 repo 相同。"""
    launcher, _ = pair
    rels = [path.relative_to(launcher).as_posix() for path in _walk(launcher)]
    assert sorted(os.listdir(launcher / "bin")) == ["python3"]
    assert not [rel for rel in rels if any(part == "pip" or part.startswith("pip-") for part in rel.split("/"))]
    bytecode = [rel for rel in rels if "__pycache__" in rel.split("/") or rel.endswith((".pyc", ".pyo"))]
    assert bytecode and all(rel.startswith(f"{SITE_REL}/yaml/") for rel in bytecode)
    assert not [rel for rel in bytecode if rel.endswith(".pyo")]
    assert not [rel for rel in rels if (launcher / rel).is_symlink()]
    assert not (launcher / "include").exists() and not (launcher / "lib64").exists()
    expected = _repo_sw_core()
    for copy in (launcher / "sw_core", launcher / SITE_REL / "sw_core"):
        actual = {path.relative_to(copy).as_posix(): _sha256(path) for path in _walk(copy) if path.is_file()}
        assert actual == expected, copy
    assert (launcher / "serialwrapd.py").read_bytes() == (ROOT / "serialwrapd.py").read_bytes()
    for version_file in (launcher / "VERSION", launcher / SITE_REL / "VERSION"):
        assert version_file.read_text(encoding="utf-8") == f"{VERSION}\n"
    assert (launcher / SITE_REL / "yaml" / "__init__.py").is_file()
    assert [name for name in os.listdir(launcher / SITE_REL) if name.lower().startswith("pyyaml-")]


@pytest.mark.process_rpc
def test_p2_pyvenv_cfg_binds_host_python_without_build_paths(pair, tmp_path_factory):
    """P2／P7：pyvenv.cfg 固定五個鍵，綁定 /usr/bin/python3.12，且不含建置機路徑。"""
    launcher, _ = pair
    text = (launcher / "pyvenv.cfg").read_text(encoding="utf-8")
    values = dict(line.split(" = ", 1) for line in text.splitlines())
    assert set(values) == {"home", "include-system-site-packages", "version", "executable", "command"}
    assert values["home"] == "/usr/bin"
    assert values["include-system-site-packages"] == "false"
    assert values["executable"] == HOST_PY
    assert values["version"].startswith("3.12.")
    assert text.isascii()
    for path in _walk(launcher):
        if path.is_file():
            data = path.read_bytes()
            assert str(launcher).encode() not in data, f"{path} 含建置路徑"
            assert str(launcher.parent.parent).encode() not in data, f"{path} 含建置暫存目錄"


@pytest.mark.process_rpc
def test_p7_assembling_py_twice_gives_same_tree(tmp_path):
    """P7：同一份輸入組兩次 py/，內容清單、權限與雜湊完全相同。"""
    first = _build_launcher_py(tmp_path / "a" / "py")
    time.sleep(1.1)  # 讓檔案時間不同，證明結果不受建置時刻影響
    second = _build_launcher_py(tmp_path / "b" / "py")
    assert _tree(first) == _tree(second)


@pytest.mark.process_rpc
def test_yd3_yaml_bytecode_is_unchecked_hash_and_reproducible(tmp_path):
    """YD3：只預編譯 yaml，雜湊旗標、來源雜湊與整棵輸出均須可重現。"""
    first = _build_launcher_py(tmp_path / "first" / "py")
    second = _build_launcher_py(tmp_path / "second" / "py")
    yaml = first / SITE_REL / "yaml"
    expected = set()
    for source in yaml.rglob("*.py"):
        cache = Path(importlib.util.cache_from_source(str(source)))
        expected.add(cache.relative_to(first).as_posix())
        assert cache.is_file(), f"缺少 yaml 編譯檔：{cache}"
        data = cache.read_bytes()
        assert data[:4] == importlib.util.MAGIC_NUMBER
        assert int.from_bytes(data[4:8], "little") == 1, "必須為 unchecked-hash"
        assert data[8:16] == importlib.util.source_hash(source.read_bytes())
        code = marshal.loads(data[16:])
        assert code.co_filename == source.relative_to(first).as_posix()
    actual = {p.relative_to(first).as_posix() for p in first.rglob("*.pyc")}
    assert actual == expected and expected
    assert _tree(first) == _tree(second)


@pytest.mark.process_rpc
def test_p2_runtime_tool_refuses_nonempty_destination(tmp_path):
    _require_host_python()
    dest = tmp_path / "py"
    dest.mkdir()
    (dest / "keep").write_text("x\n", encoding="utf-8")
    result = subprocess.run(
        [sys.executable, str(RUNTIME_TOOL), "--py-dir", str(dest), "--repo", str(ROOT), "--version", VERSION],
        capture_output=True, text=True, timeout=120, check=False)
    assert result.returncode != 0
    assert (dest / "keep").read_text(encoding="utf-8") == "x\n"


# ---------------------------------------------------------------- P3／P8：Stage 3 身分核對


def _identity() -> Any:
    return importlib.import_module("tools.stage3.daemon_identity")


def _launcher_sha() -> str:
    return hashlib.sha256(LAUNCHER_SRC.read_bytes()).hexdigest()


def _python_manifest(runtime_sha: str) -> dict[str, Any]:
    return {
        "stage": "1",
        "components": {"daemon": {
            "entry": ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"],
            "runtime": {"path": "py/bin/python3", "sha256": runtime_sha, "python_version": "3.12.3"},
            "launcher": {"path": "bin/serialwrapd", "sha256": "1" * 64},
        }},
    }


def _bundle(root: Path) -> Path:
    (root / "py" / "bin").mkdir(parents=True)
    shutil.copy2(LAUNCHER_SRC, root / "py" / "bin" / "python3")
    (root / "py" / "serialwrapd.py").write_text("# daemon\n", encoding="utf-8")
    return root


def _launcher_row(bundle: Path, **override: Any) -> dict[str, Any]:
    row = {
        "pid": 4242,
        "image_path": os.path.realpath(HOST_PY),
        "image_sha256": "2" * 64,
        "argv": [str(bundle / "py" / "bin" / "python3"), "-I", "-B", str(bundle / "py" / "serialwrapd.py")],
        "in_install": False,  # 量測端以 image 判定：主機直譯器不在安裝目錄內
        "error": None,
    }
    row.update(override)
    return row


@pytest.mark.memory_only
def test_p3_identity_accepts_launcher_daemon_of_this_bundle(tmp_path):
    """P3／P8：本安裝以啟動檔啟動的 Python daemon（image＝主機直譯器、argv[0]＝本包啟動檔）判為 python。"""
    bundle = _bundle(tmp_path / "bundle")
    identity = _identity()
    assert identity.classify(_launcher_row(bundle), _python_manifest(_launcher_sha()), str(bundle)) == (
        identity.PYTHON, None)


@pytest.mark.memory_only
def test_p3_identity_treats_other_python_processes_as_unknown(tmp_path):
    """P3：主機上別人的 Python 行程、別包的啟動檔、相對 argv[0]、別的直譯器一律不判成本安裝。"""
    bundle = _bundle(tmp_path / "bundle")
    other = _bundle(tmp_path / "other-bundle")
    identity = _identity()
    manifest = _python_manifest(_launcher_sha())
    cases = {
        "host_python_other_script": (_launcher_row(bundle, argv=[HOST_PY, "/srv/tool.py"]), identity.NOT_IN_INSTALL),
        "other_bundle_launcher": (_launcher_row(bundle, argv=[str(other / "py/bin/python3"), "-I", "-B",
                                                              str(other / "py/serialwrapd.py")]),
                                  identity.NOT_IN_INSTALL),
        "relative_argv0": (_launcher_row(bundle, argv=["py/bin/python3", "-I", "-B", "py/serialwrapd.py"]),
                           identity.NOT_IN_INSTALL),
        "argv_missing": (_launcher_row(bundle, argv=None), identity.NOT_IN_INSTALL),
        "argv_empty": (_launcher_row(bundle, argv=[]), identity.NOT_IN_INSTALL),
        "other_interpreter_image": (_launcher_row(bundle, image_path="/opt/python/bin/python3.12"),
                                    identity.IMAGE_NOT_ENTRY),
        "not_daemon_entry": (_launcher_row(bundle, argv=[str(bundle / "py/bin/python3"), "-I", "-B", "-m",
                                                         "sw_core.cli"]), identity.ARGV_NOT_ENTRY),
        "measure_error": (_launcher_row(bundle, error="image_unavailable"), identity.MEASURE_ERROR),
    }
    for name, (row, reason) in cases.items():
        assert identity.classify(row, manifest, str(bundle)) == (None, reason), name


@pytest.mark.memory_only
def test_p3_identity_keeps_copy_runtime_rule_for_052_bundles(tmp_path):
    """P3：0.5.2 形狀（runtime 是直譯器複本）仍只認 image＝bundle 複本；主機直譯器的行程不得判成本安裝。"""
    bundle = _bundle(tmp_path / "bundle")
    identity = _identity()
    manifest = _python_manifest("3" * 64)
    assert identity.classify(_launcher_row(bundle), manifest, str(bundle)) == (None, identity.NOT_IN_INSTALL)
    copy_row = _launcher_row(bundle, image_path=str(bundle / "py/bin/python3"), image_sha256="3" * 64,
                             in_install=True)
    assert identity.classify(copy_row, manifest, str(bundle)) == (identity.PYTHON, None)


def _deployed(install: Path, rows: list[dict[str, Any]]) -> dict[str, Any]:
    return {"start": {"install_dir": str(install)}, "end": {"install_dir": str(install)}, "daemon_live": rows}


@pytest.mark.memory_only
def test_p3_live_daemon_rows_from_launcher_count_as_in_install(tmp_path):
    """P3：L2／L3 的 live 量測中，argv[0] 是本安裝啟動檔的 Python daemon 不得記成「daemon 在安裝目錄外」。"""
    suites = importlib.import_module("tools.stage3.suites")
    bundle = _bundle(tmp_path / "bundle")
    other = _bundle(tmp_path / "other")
    rows = [_launcher_row(bundle), _launcher_row(bundle, pid=4243)]
    assert suites._daemon_live_violations(_deployed(bundle, rows)) == []
    foreign = [_launcher_row(bundle), _launcher_row(other)]
    assert suites._daemon_live_violations(_deployed(bundle, foreign)) == ["deployed daemon outside install"]
    host = [_launcher_row(bundle), _launcher_row(bundle, argv=[HOST_PY, "/srv/tool.py"])]
    assert suites._daemon_live_violations(_deployed(bundle, host)) == ["deployed daemon outside install"]


# ---------------------------------------------------------------- P5：Windows zip 根 bin\ 保留


@pytest.mark.memory_only
def test_p5_windows_root_bin_is_still_read_by_release_tools():
    """P5：既有工具仍讀 zip 根目錄 bin\\ 的 exe（依條件句保留並回報）；任何一處改讀版本根前不得移除。"""
    readers = {
        "scripts/rust/p7_gate_report.py": 'root / "bin/current-release.json"',
        "scripts/rust/smoke-windows-bundle.ps1": "Join-Path $root 'bin\\serialwrap.exe'",
        "scripts/rust/release_assets.py": 'root_bin = f"{top}/bin/"',
    }
    for rel, needle in readers.items():
        assert needle in (ROOT / rel).read_text(encoding="utf-8"), rel
    ps1 = (ROOT / "scripts" / "rust" / "mkbundle-windows.ps1").read_text(encoding="utf-8")
    assert "$RootBin = Join-Path $Out 'bin'" in ps1, "mkbundle-windows.ps1 仍須建立 zip 根 bin\\"


# ---------------------------------------------------------------- P7：Windows zip 可重現


def _windows_tree(root: Path, version: str = "9.9.9", created_at: str = "2026-12-20T01:02:04Z") -> Path:
    """仿 Windows bundle 根：版本根 manifest（只放 created_at 等打包需要的欄位）、版本根與 zip 根 bin\\ 的 exe。"""
    top = root / f"serialwrap-{version}-windows-x86_64"
    (top / "versions" / version / "bin").mkdir(parents=True)
    (top / "bin").mkdir()
    (top / "versions" / version / "release-manifest.json").write_text(
        json.dumps({"bundle_version": version, "created_at": created_at}), encoding="utf-8")
    (top / "versions" / version / "bin" / "serialwrap.exe").write_bytes(b"MZ cli")
    (top / "bin" / "serialwrap.exe").write_bytes(b"MZ cli")
    return top


def _stamp(top: Path, when: int) -> None:
    for path in [top, *top.rglob("*")]:
        os.utime(path, (when, when))


@pytest.mark.process_rpc
def test_p7_windows_zip_from_rebuilt_tree_is_byte_identical(tmp_path):
    """P7：tag 路徑的 Windows zip（mkbundle_windows.py zip）在重組後的樹（檔案時間不同）上位元組相同，條目時間取 manifest。"""
    import zipfile

    helper = ROOT / "scripts" / "rust" / "mkbundle_windows.py"
    zips = []
    for n, when in enumerate((1_700_000_000, 1_800_000_000)):
        top = _windows_tree(tmp_path / f"tree{n}")
        _stamp(top, when)
        out = tmp_path / f"out{n}.zip"
        result = subprocess.run([sys.executable, "-I", "-B", str(helper), "zip", "--bundle-root", str(top),
                                 "--output", str(out)], capture_output=True, text=True, timeout=60, check=False)
        assert result.returncode == 0, result.stdout + result.stderr
        zips.append(out)
    assert zips[0].read_bytes() == zips[1].read_bytes()
    with zipfile.ZipFile(zips[0]) as archive:
        assert {info.date_time for info in archive.infolist()} == {(2026, 12, 20, 1, 2, 4)}


@pytest.mark.memory_only
def test_p7_windows_rc_repackaging_from_rebuilt_tree_is_byte_identical(tmp_path):
    """P7：RC 路徑重新封裝 Windows bundle（release_assets）同樣不受檔案時間影響。"""
    import zipfile

    sys.path.insert(0, str(ROOT / "scripts" / "rust"))
    release_assets = importlib.import_module("release_assets")
    zips = []
    for n, when in enumerate((1_700_000_000, 1_800_000_000)):
        top = _windows_tree(tmp_path / f"tree{n}")
        _stamp(top, when)
        out = tmp_path / f"out{n}.zip"
        release_assets._package_windows_bundle(top, out)
        zips.append(out)
    assert zips[0].read_bytes() == zips[1].read_bytes()
    with zipfile.ZipFile(zips[0]) as archive:
        assert {info.date_time for info in archive.infolist()} == {(2026, 12, 20, 1, 2, 4)}
