# tests/test_slice21_identity_pair.py
"""Stage 3 N2：slice21 身分檢查的 A 側規則（design-newwork §5.2 P-11／P-12，§5.4 SI 列）紅燈測試。

被測物：``tests/contract_blackbox/slice21/harness.py`` 的 ``check_artifact_identity``。

介面假設（設計文件只說「傳入合成的 /proc 根」，未寫死名稱，列入 SPEC-GAPS）：

    check_artifact_identity(pid, prefix, *, proc_root="/proc")

只在環境變數 ``SW_STAGE3_DAEMON_PAIR_MANIFEST=<A 包 release-manifest.json 的絕對路徑>`` 存在時走 A 側規則（P-11）；
未設時行為與現行逐位元組相同（P-12），以本檔內嵌的現行函式複本對照。

每個「拒收」測試先確認同一場景的接受版本不 fail（避免假綠）；失敗訊息只准含受控字串（不含暫存路徑）。
本檔為 posix_only、memory_only：只讀寫暫存檔與 symlink，不啟動行程。
"""
from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path
from typing import Any

import pytest

import fakes_ab_pair as fp

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests" / "contract_blackbox" / "slice21"))
sys.path.insert(0, str(ROOT / "tests" / "contract_blackbox"))

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

PAIR_ENV = "SW_STAGE3_DAEMON_PAIR_MANIFEST"


# ---------------------------------------------------------------- 共用工具


def _harness() -> Any:
    import harness

    return harness


def _check(scene: fp.IdentityScene) -> Any:
    return _harness().check_artifact_identity(scene.pid, scene.prefix, proc_root=str(scene.proc_root))


def _scene(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> fp.IdentityScene:
    """接受版本的場景＋env；先確認它不 fail（正控）。"""
    scene = fp.make_identity_scene(tmp_path)
    monkeypatch.setenv(PAIR_ENV, str(scene.manifest_path))
    _check(scene)
    return scene


def _rejected(scene: fp.IdentityScene) -> str:
    with pytest.raises(pytest.fail.Exception) as info:
        _check(scene)
    message = str(info.value)
    assert message, "失敗訊息不得為空"
    assert str(scene.root) not in message, f"失敗訊息只准含受控字串，不得含暫存路徑：{message!r}"
    return message


# ---------------------------------------------------------------- P-11：A 側規則


def test_identity_pair_python_exec_accepted(tmp_path, monkeypatch):
    scene = fp.make_identity_scene(tmp_path)
    monkeypatch.setenv(PAIR_ENV, str(scene.manifest_path))
    manifest = fp.read_json(scene.manifest_path)
    assert manifest["components"]["daemon"]["implementation"] == "python"
    assert manifest["components"]["daemon"]["runtime"]["sha256"] == fp.sha256_file(scene.interpreter)
    assert scene.accept_cmdline()[1:3] == ["-I", "-B"]
    assert _check(scene) is None


def test_identity_pair_wrong_interpreter_rejected(tmp_path, monkeypatch):
    scene = _scene(tmp_path, monkeypatch)
    system = Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
    scene.write_proc(exe=system, cmdline=[str(system), "-I", "-B", str(scene.script)])
    _rejected(scene)


def test_identity_pair_wrong_script_rejected(tmp_path, monkeypatch):
    scene = _scene(tmp_path, monkeypatch)
    repo_script = fp.REPO_ROOT / "serialwrapd.py"
    assert repo_script.is_file()
    scene.write_proc(exe=scene.interpreter, cmdline=[str(scene.interpreter), "-I", "-B", str(repo_script)])
    _rejected(scene)


def test_identity_pair_runtime_sha_mismatch(tmp_path, monkeypatch):
    scene = _scene(tmp_path, monkeypatch)
    scene.interpreter.write_bytes("#!/bin/sh\n# 位元組與 manifest 不同的直譯器\n".encode("utf-8"))
    assert os.path.realpath(scene.proc_root / str(scene.pid) / "exe") == os.path.realpath(scene.interpreter)
    _rejected(scene)


def test_identity_pair_requires_python_manifest(tmp_path, monkeypatch):
    scene = _scene(tmp_path, monkeypatch)
    fp.rewrite_manifest(scene.bundle, lambda m: m["components"]["daemon"].__setitem__("implementation", "rust"))
    _rejected(scene)         # 其餘（exe、cmdline、runtime SHA）都不變，只有 implementation 不是 python


def test_identity_pair_prefix_outside_bundle(tmp_path, monkeypatch):
    scene = _scene(tmp_path, monkeypatch)
    outside = fp.write(scene.root / "elsewhere" / "serialwrapd", b"\x7fELF-stub\n", 0o755)
    with pytest.raises(pytest.fail.Exception) as info:      # exe、cmdline 都符合；只有 prefix[0] 不在該 manifest 目錄的 bin/ 下
        _harness().check_artifact_identity(scene.pid, [str(outside)], proc_root=str(scene.proc_root))
    assert str(scene.root) not in str(info.value), "失敗訊息只准含受控字串"


# ---------------------------------------------------------------- P-12：未設 env 時與現行逐項相同


def _legacy_expected_exe(prefix: list[str]) -> tuple[str, str | None]:
    """現行 ``_expected_exe`` 的逐字複本（P-12 的對照基準）。"""
    first = prefix[0]
    if len(prefix) >= 2 and prefix[1].endswith(".py"):
        return os.path.realpath(first), "serialwrapd.py"
    try:
        with open(first, "rb") as fp_:
            head = fp_.read(2)
    except OSError:
        head = b""
    if head == b"#!":
        py = shutil.which("python3")
        return os.path.realpath(py) if py else "", "serialwrapd.py"
    return os.path.realpath(first), None


def _legacy_check(pid: int, prefix: list[str], proc_root: str) -> None:
    """現行 ``check_artifact_identity`` 的逐字複本，只把 ``/proc`` 換成可注入的根。"""
    proc_dir = Path(proc_root) / str(pid)
    if not proc_dir.is_dir():
        return
    exe = os.path.realpath(proc_dir / "exe")
    want, script = _legacy_expected_exe(prefix)
    cmdline = (proc_dir / "cmdline").read_bytes().split(b"\0")
    ok = exe == want
    if script is not None:
        ok = ok and any(arg.endswith(script.encode()) for arg in cmdline)
    if not ok:
        pytest.fail(
            f"daemon artifact 身分不符：exe={exe!r} cmdline={cmdline!r}；預期 exe={want!r}"
            + (f"＋cmdline 含 {script}" if script else "")
        )


def _outcome(call: Any) -> tuple[str, str | None]:
    try:
        call()
    except pytest.fail.Exception as exc:
        return "fail", str(exc)
    return "ok", None


def _write_proc(proc_root: Path, pid: int, exe: Path, cmdline: list[str]) -> None:
    proc_dir = proc_root / str(pid)
    proc_dir.mkdir(parents=True, exist_ok=True)
    fp.add_symlink(proc_dir / "exe", exe)
    (proc_dir / "cmdline").write_bytes(b"\0".join(arg.encode("utf-8") for arg in cmdline) + b"\0")


def _legacy_scene(tmp_path: Path, kind: str) -> tuple[list[str], Path, list[str], Path]:
    """回傳 (prefix, 預期 exe, 預期 cmdline, 另一個不相干的 exe)。"""
    other = fp.write(tmp_path / "other" / "unrelated", b"\x7fELF-other\n", 0o755)
    if kind == "rust_elf":
        daemon = fp.write(tmp_path / "bin" / "serialwrapd", b"\x7fELF-stub\n", 0o755)
        return [str(daemon)], daemon, [str(daemon)], other
    if kind == "python_script_prefix":
        python = fp.write(tmp_path / "py" / "python3", b"\x7fELF-python\n", 0o755)
        script = fp.write(tmp_path / "py" / "serialwrapd.py", "# daemon\n")
        return [str(python), str(script)], python, [str(python), str(script)], other
    assert kind == "shell_wrapper"
    wrapper = fp.write(tmp_path / "bin" / "serialwrapd", "#!/bin/sh\nexec python3 serialwrapd.py\n", 0o755)
    python3 = shutil.which("python3")
    assert python3, "測試主機需有 python3（shell wrapper 的預期 exe）"
    return [str(wrapper)], Path(os.path.realpath(python3)), [python3, "serialwrapd.py"], other


@pytest.mark.parametrize("kind", ["rust_elf", "python_script_prefix", "shell_wrapper"])
def test_identity_without_pair_env_unchanged(tmp_path, monkeypatch, kind):
    monkeypatch.delenv(PAIR_ENV, raising=False)
    prefix, exe, cmdline, other = _legacy_scene(tmp_path, kind)
    proc_root = tmp_path / "proc"
    pid = 777
    variants = {
        "match": (exe, cmdline),
        "wrong_exe": (other, cmdline),
        "missing_script": (exe, [cmdline[0]]),
    }
    harness = _harness()
    outcomes: dict[str, tuple[str, str | None]] = {}
    for name, (variant_exe, variant_cmdline) in variants.items():
        _write_proc(proc_root, pid, variant_exe, variant_cmdline)
        legacy = _outcome(lambda: _legacy_check(pid, prefix, str(proc_root)))
        current = _outcome(lambda: harness.check_artifact_identity(pid, prefix, proc_root=str(proc_root)))
        assert current == legacy, f"{kind}/{name}：未設 env 時結果必須與現行實作逐項相同（含失敗訊息）"
        outcomes[name] = legacy
    assert outcomes["match"][0] == "ok" and outcomes["wrong_exe"][0] == "fail", "對照基準自檢：match 通過、wrong_exe 失敗"
