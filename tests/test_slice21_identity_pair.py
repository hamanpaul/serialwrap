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

import json
import os
import shutil
import sys
from pathlib import Path
from types import SimpleNamespace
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


# ---------------------------------------------------------------- Stage 3 D-PR3（Stage 3 機制設計 r4 §2.③ ID-2、ID-6）
#
# 只新增，上方既有向量不動。介面假設（設計只寫 ``role="auxiliary"``，列入 SPEC-GAPS）：
# ``check_artifact_identity`` 與 ``start_daemon`` 各加 keyword ``role``，預設 ``under_test``。


def _spy_everywhere(monkeypatch: pytest.MonkeyPatch, module: Any, name: str) -> list[tuple[tuple, dict, Any]]:
    """把 ``module.name`` 換成照常執行並記錄 (args, kwargs, 回傳值) 的 spy。

    harness 若以 ``from … import name`` 取得同一個函式，該別名也一併換掉，所以不限定實作的 import 寫法。
    """
    real = getattr(module, name)
    calls: list[tuple[tuple, dict, Any]] = []

    def spy(*args: Any, **kwargs: Any) -> Any:
        result = real(*args, **kwargs)
        calls.append((args, kwargs, result))
        return result

    harness = _harness()
    monkeypatch.setattr(module, name, spy)
    for alias, value in list(vars(harness).items()):
        if value is real:
            monkeypatch.setattr(harness, alias, spy)
    return calls


# 向量 → (分類器 reason；None 表示由守門拒收、不進分類器, 既有拒收訊息)。設計 ID-2：拒收訊息的粒度不變。
_LAYER_VECTORS: dict[str, tuple[str | None, str]] = {
    "wrong_interpreter": ("not_in_install", "daemon 行程的 exe 不是配對包的 runtime"),
    "wrong_script": ("argv_not_entry", "daemon 行程的 cmdline 不是配對包 manifest 的 entry"),
    "runtime_sha_mismatch": ("sha_mismatch", "daemon 行程的 exe 位元組與 manifest 的 runtime.sha256 不符"),
    "requires_python_manifest": (None, "配對 manifest 的 daemon 實作不是 python"),
    "prefix_outside_bundle": (None, "daemon prefix 不在配對包的 bin/ 下"),
}


def _apply_layer_vector(scene: fp.IdentityScene, vector: str) -> list[str]:
    """套用與上方既有測試相同的改動；回傳要用的啟動 prefix。"""
    if vector == "wrong_interpreter":
        system = Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
        scene.write_proc(exe=system, cmdline=[str(system), "-I", "-B", str(scene.script)])
    elif vector == "wrong_script":
        scene.write_proc(exe=scene.interpreter,
                         cmdline=[str(scene.interpreter), "-I", "-B", str(fp.REPO_ROOT / "serialwrapd.py")])
    elif vector == "runtime_sha_mismatch":
        scene.interpreter.write_bytes("#!/bin/sh\n# 位元組與 manifest 不同的直譯器\n".encode("utf-8"))
    elif vector == "requires_python_manifest":
        fp.rewrite_manifest(scene.bundle, lambda m: m["components"]["daemon"].__setitem__("implementation", "rust"))
    else:
        assert vector == "prefix_outside_bundle"
        return [str(fp.write(scene.root / "elsewhere" / "serialwrapd", b"\x7fELF-stub\n", 0o755))]
    return scene.prefix


@pytest.mark.parametrize("vector", ["accepted", *_LAYER_VECTORS])
def test_pair_identity_layers_use_shared_classifier(tmp_path, monkeypatch, vector):
    """T-39（ID-2、ID-6）：P-11 三層——宣告守門、啟動入口守門，再以 ``live_daemon(proc_root=…)`` 量測並交共用分類器。

    每個向量都先跑接受版場景，確認分類器真的被呼叫一次並回 python；否則兩個守門向量的「不呼叫分類器」在
    harness 從不使用分類器時也會成立。
    """
    from realhw import deployed_content
    from tools.stage3 import daemon_identity

    scene = fp.make_identity_scene(tmp_path)
    monkeypatch.setenv(PAIR_ENV, str(scene.manifest_path))
    classified = _spy_everywhere(monkeypatch, daemon_identity, "classify")
    measured = _spy_everywhere(monkeypatch, deployed_content, "live_daemon")

    assert _check(scene) is None
    assert [result for _, _, result in classified] == [("python", None)], "行程實測必須交給共用分類器"
    assert [row["pid"] for _, _, row in measured] == [scene.pid]
    assert [str(kwargs.get("proc_root")) for _, kwargs, _ in measured] == [str(scene.proc_root)]
    args, kwargs, _ = classified[0]
    assert measured[0][2] in [*args, *kwargs.values()], "分類器的輸入必須是 live_daemon 的量測列"
    if vector == "accepted":
        return

    classified.clear()
    prefix = _apply_layer_vector(scene, vector)
    with pytest.raises(pytest.fail.Exception) as info:
        _harness().check_artifact_identity(scene.pid, prefix, proc_root=str(scene.proc_root))
    message = str(info.value)
    reason, expected_message = _LAYER_VECTORS[vector]
    assert expected_message in message
    assert str(scene.root) not in message, f"失敗訊息只准含受控字串，不得含暫存路徑：{message!r}"
    expected = [] if reason is None else [(None, reason)]
    assert [result for _, _, result in classified] == expected


class _StubTarget:
    """``start_daemon`` 的 FakeTarget 替身：不開 PTY，只回 by-id 連結路徑。"""

    link_path: Path | None = None

    def start(self, by_id_dir: Path, name: str) -> Path:
        self.link_path = Path(by_id_dir) / name
        return self.link_path

    def stop(self) -> None:
        return None


def _start_in_process(harness: Any, scene: fp.IdentityScene, root: Path, prefix: list[str], **kwargs: Any) -> Any:
    """執行真正的 ``start_daemon``，行程、PTY 與 RPC 換成替身；行程身分取自場景的合成 /proc。"""

    class Proc:
        pid = scene.pid
        returncode: int | None = None

        def poll(self) -> int | None:
            return self.returncode

        def wait(self, timeout: float | None = None) -> int:
            self.returncode = 0
            return 0

    real_check = harness.check_artifact_identity

    def check(*args: Any, **check_kwargs: Any) -> Any:
        return real_check(*args, **{**check_kwargs, "proc_root": str(scene.proc_root)})

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(harness.subprocess, "Popen", lambda *args, **popen_kwargs: Proc())
        patch.setattr(harness, "_make_target", lambda *args, **target_kwargs: _StubTarget())
        patch.setattr(harness.Slice21Daemon, "rpc", lambda self, method, params=None, timeout=10.0: {"ok": True})
        patch.setattr(harness, "check_artifact_identity", check)
        started = harness.start_daemon(root, daemon=prefix, login=False, **kwargs)
        assert started.proc.pid == scene.pid
        assert started.stop() == 0
    return started


def _foreign_daemon(scene: fp.IdentityScene, root: Path) -> tuple[Path, list[str]]:
    """另一個 bundle（dev bundle 佈局）的 daemon，並讓場景的行程執行它；回傳 (bundle 根, 啟動 prefix)。"""
    version = "9.9.9"
    release = root / "versions" / version
    daemon = fp.write(release / "bin" / "serialwrapd", b"\x7fELF-other-bundle\n", 0o755)
    fp.write(root / "bin" / "serialwrap", b"\x7fELF-other-cli\n", 0o755)
    fp.write(release / "release-manifest.json", json.dumps({
        "bundle_version": version,
        "components": {"cli": {"version": version}, "daemon": {"version": version, "implementation": "rust"}},
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }))
    scene.write_proc(exe=daemon, cmdline=[str(daemon)])
    return root, [str(daemon)]


def test_pair_identity_skips_declared_auxiliary_daemon(tmp_path, monkeypatch):
    """T-43（ID-6）：設了 A 配對 env，以其他 bundle 的 daemon 啟動，呼叫端宣告 ``role="auxiliary"`` → 不 fail。

    三條路徑都走真正的 harness 程式碼：``check_artifact_identity``、``start_daemon``，以及目前唯一核准的呼叫點
    ``prepare_v051_ci_thin_bundles.verify_bundle``。後者以子行程跑版本 probe（probe 不帶 role），所以 role 必須
    經它交給子行程的環境變數生效，而且不得留在本行程（否則之後的受測 daemon 也會被放過）。
    """
    import prepare_v051_ci_thin_bundles as prepare

    harness = _harness()
    scene = _scene(tmp_path / "scene", monkeypatch)
    bundle, prefix = _foreign_daemon(scene, tmp_path / "other")
    with pytest.raises(pytest.fail.Exception):        # 前提：同一個 daemon 沒有宣告 role 時會被攔下
        harness.check_artifact_identity(scene.pid, prefix, proc_root=str(scene.proc_root))

    assert harness.check_artifact_identity(
        scene.pid, prefix, proc_root=str(scene.proc_root), role="auxiliary") is None
    _start_in_process(harness, scene, tmp_path / "direct", prefix, role="auxiliary")
    with pytest.raises((ValueError, pytest.fail.Exception)):   # 只認得 auxiliary；其他值不得當成放行
        harness.check_artifact_identity(scene.pid, prefix, proc_root=str(scene.proc_root), role="helper")

    probe_envs: list[dict[str, str]] = []

    def fake_run(argv: list[str], **kwargs: Any) -> Any:
        if argv[1:] == ["--version"]:
            return SimpleNamespace(returncode=0, stdout="serialwrap 9.9.9\n", stderr="")
        assert str(prepare.DAEMON_PROBE) in argv, argv
        probe_envs.append(dict(kwargs["env"]))
        return SimpleNamespace(returncode=0, stdout="9.9.9\n", stderr="")

    before = dict(os.environ)
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(prepare.subprocess, "run", fake_run)
        assert prepare.verify_bundle(bundle, "9.9.9", target_dir=tmp_path)["daemon_rpc_version"] == "9.9.9"
    assert dict(os.environ) == before, "role 宣告不得留在呼叫端行程的環境"
    assert len(probe_envs) == 1
    with pytest.MonkeyPatch.context() as patch:       # probe 子行程看到的 SW_* 環境（SERIALWRAP_* 已被清掉）
        for key, value in probe_envs[0].items():
            if key.startswith("SW_"):
                patch.setenv(key, value)
        _start_in_process(harness, scene, tmp_path / "probe", prefix)


def test_pair_identity_undeclared_foreign_prefix_still_fails(tmp_path, monkeypatch):
    """T-43a（ID-6）：設了 A 配對 env，以 repo 基線 ``py-serialwrapd`` 啟動、沒有宣告 role → 仍 fail。

    守門列（現況即通過）。不是恆真：``_scene`` 先確認同一場景的接受版本不 fail；role 若改由前綴推斷，
    「前綴不在配對包」會被當成輔助 daemon 放行，本測試就會失敗。直接檢查與 ``start_daemon`` 兩條路徑都驗。
    """
    harness = _harness()
    scene = _scene(tmp_path / "scene", monkeypatch)
    _start_in_process(harness, scene, tmp_path / "accepted", scene.prefix)

    baseline = [str(fp.REPO_ROOT / "tests" / "contract_blackbox" / "bin" / "py-serialwrapd")]
    assert Path(baseline[0]).is_file()
    system = Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
    scene.write_proc(exe=system, cmdline=[str(system), str(fp.REPO_ROOT / "serialwrapd.py")])
    for call in (
        lambda: harness.check_artifact_identity(scene.pid, baseline, proc_root=str(scene.proc_root)),
        lambda: _start_in_process(harness, scene, tmp_path / "foreign", baseline),
    ):
        with pytest.raises(pytest.fail.Exception) as info:
            call()
        assert "A 配對包" in str(info.value)


def test_pair_identity_still_checks_under_test_daemon(tmp_path, monkeypatch):
    """T-44（ID-6）：以本側前綴啟動，但行程的 exe 是 A 包的 launcher、不是 A runtime → 仍 fail。

    守門列（現況即通過）。不是恆真：同一場景只換 exe，接受版本（``_scene`` 與 ``start_daemon``）不 fail。
    """
    harness = _harness()
    scene = _scene(tmp_path / "scene", monkeypatch)
    _start_in_process(harness, scene, tmp_path / "accepted", scene.prefix)

    launcher = Path(scene.prefix[0])
    assert os.path.realpath(launcher).startswith(os.path.realpath(scene.bundle) + os.sep)
    scene.write_proc(exe=launcher, cmdline=scene.accept_cmdline())
    assert "exe 不是配對包的 runtime" in _rejected(scene)
    with pytest.raises(pytest.fail.Exception):
        _start_in_process(harness, scene, tmp_path / "launcher", scene.prefix)
