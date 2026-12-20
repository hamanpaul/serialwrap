"""Stage 3 D-PR0：A 側身分基礎（共用分類器與量測 argv）的紅燈測試。

出處：Stage 3 機制設計 r4 §3 情況表 T-33、T-34、T-39a；規則見 §2.③ ID-1（量測列加 argv、不升
``deployed-content.v1``）與 ID-2（共用分類器、``live_daemon`` 的 ``proc_root``）。

被測物（本輪都尚不存在，測試各自在函式內取用，所以每個節點各自失敗、不會讓整個檔收集失敗）：

- ``tools.stage3.daemon_identity.classify(measurement, manifest, bundle_root)``，回傳 ``(implementation, reason)``；
- ``realhw.deployed_content.live_daemon(pid, install, *, proc_root=None)`` 量測列新增 ``argv``。

介面假設（設計只寫「輸入是一筆 live 量測、本側 release manifest 與 bundle 根目錄」，未寫死簽章）：

- ``measurement``：``live_daemon()`` 回傳的列（``image_path``、``image_sha256``、``argv``、``in_install``、``error``，另有 ``pid``）；
- ``manifest``：已解析成 dict 的本側 release manifest（不是路徑）；
- ``bundle_root``：``pathlib.Path``；
- ``implementation`` 為字串 ``"python"``／``"rust"`` 或 ``None``；``reason`` 為字串代碼（``str`` 列舉亦相容），
  分類成功時為 ``None``。
"""
from __future__ import annotations

import hashlib
import importlib
import os
import pathlib
import subprocess
import sys
import time
from typing import Any

import pytest

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]

# 分類器與量測函式都尚未實作：一律在測試函式內取用，缺功能時由該測試自己失敗。


def _classify(measurement: Any, manifest: Any, bundle_root: pathlib.Path) -> tuple[Any, Any]:
    module = importlib.import_module("tools.stage3.daemon_identity")
    result = module.classify(measurement, manifest, bundle_root)
    assert isinstance(result, tuple) and len(result) == 2, f"classify 必須回傳 (implementation, reason)：{result!r}"
    return result


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---------------------------------------------------------------- T-33：合成的 A、B 兩包

# A、B 兩包的 launcher、runtime、腳本位元組刻意完全相同：SHA 相同，只有 realpath 與 argv 能分出是哪一包（發現 5）。
LAUNCHER_BYTES = "#!/bin/sh\n# 兩包共用的 launcher 位元組\n".encode("utf-8")
RUNTIME_BYTES = b"\x7fELF-shared-runtime\n"
SCRIPT_BYTES = "# 兩包共用的 serialwrapd 腳本\n".encode("utf-8")
LAUNCHER_SHA = _sha256_bytes(LAUNCHER_BYTES)
RUNTIME_SHA = _sha256_bytes(RUNTIME_BYTES)

LAUNCHER_REL = "bin/serialwrapd"
RUNTIME_REL = "py/bin/python3"
SCRIPT_REL = "py/serialwrapd.py"

A_ENTRY = [RUNTIME_REL, "-I", "-B", SCRIPT_REL]   # A 包：entry[0] 指向 runtime
B_ENTRY = [LAUNCHER_REL]                          # B 包：entry[0] 指向 launcher


def _real(path: pathlib.Path) -> pathlib.Path:
    return pathlib.Path(os.path.realpath(path))


def _write_pack(root: pathlib.Path, *, implementation: str, entry: list[str], with_runtime: bool) -> tuple[dict[str, Any], pathlib.Path]:
    """寫出一個合成 bundle，回傳 (release manifest 的 dict, 已解析的 bundle 根目錄)。"""
    root.mkdir(parents=True, exist_ok=True)
    (root / "bin").mkdir(exist_ok=True)
    (root / LAUNCHER_REL).write_bytes(LAUNCHER_BYTES)
    daemon: dict[str, Any] = {
        "implementation": implementation,
        "entry": list(entry),
        "launcher": {"path": LAUNCHER_REL, "sha256": LAUNCHER_SHA},
    }
    if with_runtime:
        (root / "py" / "bin").mkdir(parents=True, exist_ok=True)
        (root / RUNTIME_REL).write_bytes(RUNTIME_BYTES)
        (root / SCRIPT_REL).write_bytes(SCRIPT_BYTES)
        daemon["runtime"] = {"path": RUNTIME_REL, "python_version": "3.12.0", "sha256": RUNTIME_SHA}
    return {"components": {"daemon": daemon}}, _real(root)


def _measurement(
    image: pathlib.Path | None,
    argv: list[str] | None,
    *,
    in_install: bool = True,
    error: str | None = None,
) -> dict[str, Any]:
    """與 ``live_daemon()`` 同形的一筆量測；SHA 取自 image 的實際位元組。"""
    return {
        "pid": 4242,
        "image_path": str(image) if image is not None else None,
        "image_sha256": _sha256_bytes(image.read_bytes()) if image is not None and image.is_file() else None,
        "argv": argv,
        "in_install": in_install,
        "error": error,
    }


T33_CASES = [
    "a_runtime_entry",
    "a_launcher",
    "a_runtime_foreign_script",
    "a_outside_install",
    "a_error",
    "b_launcher",
    "b_runtime",
    "b_stage3_no_runtime",
]

# (implementation, reason)：只有 a_runtime_entry 判 python，b_launcher 與 b_stage3_no_runtime 判 rust，
# 其餘一律 None；reason 依 ID-2 的固定順序取第一個不成立的檢查。
T33_EXPECTED: dict[str, tuple[str | None, str | None]] = {
    "a_runtime_entry": ("python", None),
    "a_launcher": (None, "image_not_entry"),
    "a_runtime_foreign_script": (None, "argv_not_entry"),
    "a_outside_install": (None, "not_in_install"),
    "a_error": (None, "measure_error"),
    "b_launcher": ("rust", None),
    "b_runtime": (None, "image_not_entry"),
    "b_stage3_no_runtime": ("rust", None),
}


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("case", T33_CASES)
def test_classify(tmp_path: pathlib.Path, case: str) -> None:
    """T-33：合成量測與 manifest，A、B 兩包 SHA 相同；分類器只依 entry 指向的元件、realpath 與 argv 判定。"""
    a_manifest, a_root = _write_pack(tmp_path / "pack-a", implementation="python", entry=A_ENTRY, with_runtime=True)
    b_manifest, b_root = _write_pack(tmp_path / "pack-b", implementation="rust", entry=B_ENTRY, with_runtime=True)
    # 前提自檢：兩包各檔位元組相同（SHA 相同）、位置不同；只比 SHA 分不出是哪一包
    assert a_root != b_root
    for rel in (LAUNCHER_REL, RUNTIME_REL, SCRIPT_REL):
        assert (a_root / rel).read_bytes() == (b_root / rel).read_bytes()

    if case == "a_runtime_entry":
        manifest, root = a_manifest, a_root
        measurement = _measurement(
            _real(a_root / RUNTIME_REL), [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(a_root / SCRIPT_REL))]
        )
    elif case == "a_launcher":
        # 行程是 launcher 本身，不是 entry[0] 所指的 runtime；A 的 entry 不改
        manifest, root = a_manifest, a_root
        measurement = _measurement(_real(a_root / LAUNCHER_REL), [str(a_root / LAUNCHER_REL)])
    elif case == "a_runtime_foreign_script":
        # image 是 A 的 runtime 且 SHA 相符，但直譯器跑的是 A 包外的腳本
        manifest, root = a_manifest, a_root
        foreign = tmp_path / "foreign" / "serialwrapd.py"
        foreign.parent.mkdir(parents=True)
        foreign.write_bytes(SCRIPT_BYTES)
        measurement = _measurement(
            _real(a_root / RUNTIME_REL), [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(foreign))]
        )
    elif case == "a_outside_install":
        # in_install 為假；image 也不是 entry 所指的元件，驗證 not_in_install 先於 image_not_entry
        manifest, root = a_manifest, a_root
        outside = tmp_path / "outside" / "python3"
        outside.parent.mkdir(parents=True)
        outside.write_bytes(RUNTIME_BYTES)
        measurement = _measurement(
            _real(outside), [str(outside), "-I", "-B", str(_real(a_root / SCRIPT_REL))], in_install=False
        )
    elif case == "a_error":
        # 量測失敗（live_daemon 的 image_unavailable 形狀：image 為 None、in_install 為假）；measure_error 先於 not_in_install
        manifest, root = a_manifest, a_root
        measurement = _measurement(None, None, in_install=False, error="image_unavailable")
    elif case == "b_launcher":
        manifest, root = b_manifest, b_root
        measurement = _measurement(_real(b_root / LAUNCHER_REL), [str(b_root / LAUNCHER_REL)])
    elif case == "b_runtime":
        # B 的 entry[0] 指向 launcher；行程是 B 包的 runtime（SHA 與 A 的 runtime 相同）→ 不是 entry 所指的元件
        manifest, root = b_manifest, b_root
        measurement = _measurement(
            _real(b_root / RUNTIME_REL), [str(b_root / RUNTIME_REL), "-I", "-B", str(_real(b_root / SCRIPT_REL))]
        )
    else:
        assert case == "b_stage3_no_runtime"
        # Stage 3 退役形狀：manifest 沒有 runtime，分類器只走 rust 分支、不讀 runtime 欄位，不算錯誤
        retired_manifest, retired_root = _write_pack(
            tmp_path / "pack-b-retired", implementation="rust", entry=B_ENTRY, with_runtime=False
        )
        assert "runtime" not in retired_manifest["components"]["daemon"]
        manifest, root = retired_manifest, retired_root
        measurement = _measurement(_real(retired_root / LAUNCHER_REL), [str(retired_root / LAUNCHER_REL)])

    implementation, reason = _classify(measurement, manifest, root)
    expected_impl, expected_reason = T33_EXPECTED[case]
    assert (implementation, reason) == (expected_impl, expected_reason), case


# ---------------------------------------------------------------- T-34：量測列含 argv

# 已知 argv：含空白、非 ASCII 與中段空字串，確保 /proc/<pid>/cmdline 的逐項還原不被截斷或濾掉
KNOWN_TAIL = ["含 空白 的參數", "", "--marker=dpr0"]
READY_DEADLINE_S = 30.0

CHILD_SCRIPT = (
    "import os, sys\n"
    "ready = sys.argv[1]\n"
    "tmp = ready + '.tmp'\n"
    "with open(tmp, 'w') as handle:\n"
    "    handle.write(str(os.getpid()))\n"
    "os.replace(tmp, ready)\n"
    "sys.stdin.read()\n"   # 寫出 ready 檔後阻塞在 stdin，直到測試關閉 stdin 才結束
)

MEASURE_DOC_KEYS = frozenset({
    "schema_version", "measured_at", "cli_configured", "cli_resolved", "cli_sha256", "install_dir",
    "release_manifest_sha256", "bundle_tree_sha256", "runtime_tree_sha256", "entry_dir_sha256",
    "daemon_configured", "daemon_resolved", "daemon_sha256", "error",
})


def _spawn_ready_child(argv: list[str], stderr_path: pathlib.Path) -> subprocess.Popen[bytes]:
    with stderr_path.open("wb") as stderr:
        return subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=stderr)


def _await_ready(child: subprocess.Popen[bytes], ready: pathlib.Path, stderr_path: pathlib.Path) -> None:
    """只等明確事件：ready 檔出現；子行程提早結束或逾時即失敗。"""
    deadline = time.monotonic() + READY_DEADLINE_S
    while not ready.exists():
        if child.poll() is not None:
            detail = stderr_path.read_text(encoding="utf-8", errors="replace")
            pytest.fail(f"子行程在寫出 ready 檔前就結束了：rc={child.returncode}；stderr={detail!r}")
        if time.monotonic() > deadline:
            pytest.fail(f"等不到 ready 檔：{READY_DEADLINE_S} 秒上限已到")
        time.sleep(0.01)


def _reap(child: subprocess.Popen[bytes]) -> None:
    """結束並回收子行程：先關 stdin 讓它自行離開，逾時才強制結束。"""
    try:
        if child.stdin is not None:
            child.stdin.close()
    except OSError:
        pass
    try:
        child.wait(timeout=10.0)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=10.0)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_live_daemon_records_argv(tmp_path: pathlib.Path) -> None:
    """T-34：起一個 Python 子行程，argv 為已知值，等它寫出 ready 檔後量測；量測列含 argv 且等於已知值。"""
    import realhw.deployed_content as dc

    script = tmp_path / "ready_child.py"
    script.write_text(CHILD_SCRIPT, encoding="utf-8")
    ready = tmp_path / "ready.flag"
    known_argv = [sys.executable, "-I", "-B", str(script), str(ready), *KNOWN_TAIL]
    image = pathlib.Path(os.path.realpath(sys.executable))

    stderr_path = tmp_path / "child.stderr"
    child = _spawn_ready_child(known_argv, stderr_path)
    try:
        _await_ready(child, ready, stderr_path)
        assert ready.read_text(encoding="utf-8") == str(child.pid), "ready 檔必須由被量測的那個行程寫出"
        assert child.poll() is None, "量測時子行程必須仍在執行"
        row = dc.live_daemon(child.pid, image.parent)

        assert "argv" in row, "量測列必須含 argv（ID-1）"
        assert row["argv"] == known_argv
        # 既有欄位不變
        assert row["pid"] == child.pid
        assert row["image_path"] == str(image)
        assert row["image_sha256"] == _sha256_bytes(image.read_bytes())
        assert row["in_install"] is True
        assert row["error"] is None
    finally:
        _reap(child)
    assert child.returncode is not None, "子行程必須已被回收"

    # deployed-content.v1：measure() 文件欄位不變，不因 argv 而新增欄位或升版（P-41）
    cli = tmp_path / "bin" / "serialwrap"
    cli.parent.mkdir()
    cli.write_bytes(b"cli")
    doc = dc.measure(cli)
    assert doc["schema_version"] == "deployed-content.v1"
    assert set(doc) == MEASURE_DOC_KEYS
    assert "argv" not in doc and "daemon_live" not in doc


# ---------------------------------------------------------------- T-39a：分類器與 P-11 行程實測向量的一致性

T39A_VECTORS = [
    "accepted",
    "wrong_interpreter",
    "wrong_script",
    "runtime_sha_mismatch",
    "guard_only_requires_python_manifest",
    "guard_only_prefix_outside_bundle",
]
GUARD_ONLY = frozenset({"guard_only_requires_python_manifest", "guard_only_prefix_outside_bundle"})

# 前 4 個向量：P-11 通過 ⇔ 分類器判 python；P-11 拒收時分類器的 reason 依 ID-2 固定順序（設計 T-39 第 2 點）
T39A_REJECT_REASON = {
    "wrong_interpreter": "not_in_install",     # 系統直譯器在配對包外
    "wrong_script": "argv_not_entry",
    "runtime_sha_mismatch": "sha_mismatch",
}

# 後 2 個守門向量：分類器會讀的欄位與接受向量相同，結果仍是 python；這兩個向量由 P-11 的守門拒收
GUARD_SCOPE_NOTE = (
    "守門向量不在分類器範圍：分類器會讀的欄位（量測列與 manifest 的 entry／launcher／runtime）與接受向量相同，"
    "結果仍是 python；宣告守門與啟動入口守門由 P-11（slice21 harness）負責"
)


def _fakes_ab_pair() -> Any:
    import fakes_ab_pair

    return fakes_ab_pair


def _pair_harness(monkeypatch: pytest.MonkeyPatch) -> Any:
    for sub in ("tests/contract_blackbox", "tests/contract_blackbox/slice21"):
        monkeypatch.syspath_prepend(str(REPO_ROOT / sub))
    import harness

    return harness


def _classifier_inputs(scene: Any) -> dict[str, Any]:
    """分類器會讀的全部來源：合成 /proc 的 exe 與 cmdline、runtime 檔位元組，以及 manifest 的 entry／launcher／runtime。"""
    fp = _fakes_ab_pair()
    proc_dir = scene.proc_root / str(scene.pid)
    daemon = fp.read_json(scene.manifest_path)["components"]["daemon"]
    return {
        "exe_link": os.readlink(proc_dir / "exe"),
        "cmdline": (proc_dir / "cmdline").read_bytes(),
        "runtime_file_sha256": fp.sha256_file(scene.interpreter),
        "entry": daemon["entry"],
        "launcher": daemon["launcher"],
        "runtime": daemon["runtime"],
    }


def _apply_vector(scene: Any, vector: str) -> list[str]:
    """把場景改成指定向量，回傳餵給 P-11 的啟動 prefix（與 tests/test_slice21_identity_pair.py 的場景相同）。"""
    fp = _fakes_ab_pair()
    prefix = list(scene.prefix)
    if vector == "wrong_interpreter":
        system = pathlib.Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
        scene.write_proc(exe=system, cmdline=[str(system), "-I", "-B", str(scene.script)])
    elif vector == "wrong_script":
        repo_script = fp.REPO_ROOT / "serialwrapd.py"
        assert repo_script.is_file()
        scene.write_proc(exe=scene.interpreter, cmdline=[str(scene.interpreter), "-I", "-B", str(repo_script)])
    elif vector == "runtime_sha_mismatch":
        scene.interpreter.write_bytes("#!/bin/sh\n# 位元組與 manifest 不同的直譯器\n".encode("utf-8"))
    elif vector == "guard_only_requires_python_manifest":
        # 只改宣告的 implementation；其餘（exe、cmdline、runtime SHA）都不變
        fp.rewrite_manifest(scene.bundle, lambda m: m["components"]["daemon"].__setitem__("implementation", "rust"))
    elif vector == "guard_only_prefix_outside_bundle":
        # 只換啟動 prefix；量測與 manifest 完全不變（行程本身看不到 prefix）
        outside = fp.write(scene.root / "elsewhere" / "serialwrapd", b"\x7fELF-stub\n", 0o755)
        prefix = [str(outside)]
    else:
        assert vector == "accepted"
    return prefix


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("vector", T39A_VECTORS)
def test_classifier_agrees_with_pair_identity_vectors(
    tmp_path: pathlib.Path,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Any,
    vector: str,
) -> None:
    """T-39a：以 P-11 的既有場景建合成 /proc，經 ``live_daemon(..., proc_root=...)`` 量測後餵給分類器；
    同一場景也餵給現行 ``_pair_identity_failure``（不改 harness）。

    前 4 個向量：P-11 通過 ⇔ 分類器判 python。後 2 個守門向量：P-11 拒收，分類器仍判 python，
    並明確記錄「不在分類器範圍，由 P-11 守門負責」。
    """
    import realhw.deployed_content as dc

    fp = _fakes_ab_pair()
    harness = _pair_harness(monkeypatch)
    scene = fp.make_identity_scene(tmp_path)
    accepted_inputs = _classifier_inputs(scene)

    prefix = _apply_vector(scene, vector)

    # 現行 P-11：這一半在現行程式上就能算出
    p11_failure = harness._pair_identity_failure(scene.proc_root / str(scene.pid), prefix, str(scene.manifest_path))
    assert (p11_failure is None) == (vector == "accepted"), f"P-11 對 {vector} 的結論與既有測試不符：{p11_failure!r}"

    # 同一場景經共用量測函式與分類器
    row = dc.live_daemon(scene.pid, scene.bundle, proc_root=str(scene.proc_root))
    assert row["pid"] == scene.pid
    manifest = fp.read_json(scene.manifest_path)
    implementation, reason = _classify(row, manifest, scene.bundle)

    if vector in GUARD_ONLY:
        record_property("scope_note", GUARD_SCOPE_NOTE)
        assert p11_failure is not None, "守門向量必須被 P-11 拒收"
        assert _classifier_inputs(scene) == accepted_inputs, "守門向量的分類器輸入必須與接受向量完全相同"
        assert (implementation, reason) == ("python", None), GUARD_SCOPE_NOTE
        return

    assert (implementation == "python") == (p11_failure is None), (
        f"{vector}：P-11 結論 {p11_failure!r} 與分類器結果 {(implementation, reason)!r} 不一致"
    )
    if vector == "accepted":
        assert (implementation, reason) == ("python", None)
    else:
        assert implementation is None
        assert reason == T39A_REJECT_REASON[vector]
