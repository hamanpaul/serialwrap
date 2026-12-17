# tests/test_stage3_ab_pair_runtime.py
"""Stage 3 N2：A 配對包的動態 pairing（design-newwork §5.2 P-10，§5.4 APR 列）紅燈測試。

用「真實」A 包啟動拋棄式 daemon（全部 ``SERIALWRAP_*`` 目錄指向暫存、on-demand 監管），以 ``serialwrap doctor`` 驗證
``version_pairing`` 與 ``daemon_code_current`` 兩項；其他 doctor 項（例如 ``single_daemon`` 看到本機 production daemon）
不納入判定。

真實輸入來自環境變數（本機不得執行 cargo 與 ``mkbundle.sh``，輸入由 T6 彩排環境或擁有者提供）：

- ``SW_AB_PAIR_REAL_CANDIDATE``：真實候選 B（Stage 2 或 Stage 3）的 bundle 根；
- ``SW_AB_PAIR_REAL_REPO``：HEAD 等於 B 的 ``git_revision``、工作樹乾淨的 checkout；
- ``SW_AB_PAIR_REAL_PY_BUNDLE``（選配）：已建好的同 revision Stage 1 bundle 根；省略時由 builder 呼叫 mkbundle。

builder 不存在時（現況）測試在載入 builder 時就失敗（紅燈）；builder 存在但沒有真實輸入時於其後 skip，並在回報列為
REMAINING（需真實輸入的實跑）。

安全：只用 ``slice21`` harness 的隔離根（拋棄式 daemon＋PTY 假 DUT）；不碰 production daemon、``~/.config/serialwrap``、
``~/.local/state/serialwrap`` 與任何 ``/dev/tty*``。每個測試結束都確認自己起的 daemon 行程已結束。

本檔為 posix_only、process_rpc（依 §5.4 表）。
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

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

PAIR_ENV = "SW_STAGE3_DAEMON_PAIR_MANIFEST"
CANDIDATE_ENV = "SW_AB_PAIR_REAL_CANDIDATE"
REPO_ENV = "SW_AB_PAIR_REAL_REPO"
PY_BUNDLE_ENV = "SW_AB_PAIR_REAL_PY_BUNDLE"

_PACKS: dict[str, Path] = {}


def _real_pack(factory: pytest.TempPathFactory) -> Path:
    """以真實輸入建出 A 包（同一個 pytest 行程只建一次）；沒有真實輸入就 skip（在 builder 載入之後）。"""
    fp.builder()                                    # 功能不存在時在此失敗（紅燈）
    if "pack" in _PACKS:
        return _PACKS["pack"]
    missing = [name for name in (CANDIDATE_ENV, REPO_ENV) if not os.environ.get(name)]
    if missing:
        pytest.skip(f"需要真實輸入的環境變數：{', '.join(missing)}（本機不得跑 cargo／mkbundle，由 T6 彩排環境提供）")
    out = factory.mktemp("real-pack") / "A"
    argv = ["--candidate", os.environ[CANDIDATE_ENV], "--repo", os.environ[REPO_ENV], "--out", str(out)]
    if os.environ.get(PY_BUNDLE_ENV):
        argv += ["--py-bundle", os.environ[PY_BUNDLE_ENV]]
    run = fp.quiet_run(argv)
    assert run.rc == 0, f"真實輸入建包失敗：rc={run.rc}"
    assert run.last is not None and run.last.get("ok") is True
    assert fp.sha256_file(out / "release-manifest.json") == run.last["manifest_sha256"]
    _PACKS["pack"] = out
    return out


def _doctor_checks(daemon: Any) -> dict[str, dict[str, Any]]:
    report = daemon.sw("doctor", timeout=60.0)
    checks = report.get("checks")
    assert isinstance(checks, list), f"doctor 沒有回傳 checks：rc={report.get('_rc')} stderr={report.get('_stderr', '')[-300:]!r}"
    return {item["check"]: item for item in checks}


def _run_daemon(pack: Path, root: Path, monkeypatch: pytest.MonkeyPatch) -> dict[str, dict[str, Any]]:
    """啟動拋棄式 daemon、跑 doctor，結束後確認行程已消失；回傳 doctor 各項。"""
    import harness

    monkeypatch.setenv(PAIR_ENV, str(pack / "release-manifest.json"))
    daemon = harness.start_daemon(root, daemon=[str(pack / "bin" / "serialwrapd")], cli=[str(pack / "bin" / "serialwrap")])
    pid = daemon.proc.pid
    try:
        exe = os.path.realpath(f"/proc/{pid}/exe")
        health = daemon.rpc("health.status", {})
        checks = _doctor_checks(daemon)
        checks["_exe"] = {"exe": exe}
        checks["_health"] = {"version": health.get("version"), "code_path": health.get("code_path")}
        return checks
    finally:
        daemon.stop()
        assert daemon.proc.poll() is not None, "拋棄式 daemon 必須已結束"
        assert not Path(f"/proc/{pid}").exists(), "不得留下殘留行程"


def test_pair_doctor_pairing_and_code_current_ok(tmp_path, tmp_path_factory, monkeypatch):
    pack = _real_pack(tmp_path_factory)
    checks = _run_daemon(pack, tmp_path / "inst", monkeypatch)
    assert checks["version_pairing"]["ok"] is True, checks["version_pairing"]
    current = checks["daemon_code_current"]
    assert current["ok"] is True, current
    assert str(current.get("detail", "")).startswith("daemon 與目前安裝的程式碼相同"), \
        f"daemon_code_current 必須真的比對過（略過時 ok 也是 true，不能當證據）：{current}"
    assert checks["_exe"]["exe"] == os.path.realpath(pack / "py" / "bin" / "python3"), "daemon 行程必須是 A 包 runtime"


def _daemon_version_files(pack: Path) -> list[Path]:
    """daemon 版本的兩份來源。

    ``sw_core/version.py`` 的 ``resolve_version()`` 讀 ``sw_core/../VERSION``；A 包的 runtime（``-I -B``）從 venv 的
    ``site-packages`` 載入 ``sw_core``，所以 daemon 回報的版本來自 ``site-packages/VERSION``，不是 ``py/VERSION``。
    ``mkbundle.sh`` 兩處都寫同一個版本，竄改版本必須同步改兩份，否則 daemon 仍回報原版本、配對檢查不會紅。
    """
    sites = sorted((pack / "py" / "lib").glob("python*/site-packages/VERSION"))
    assert len(sites) == 1, f"A 包的 site-packages/VERSION 必須恰有一份：{[str(p) for p in sites]}"
    return [pack / "py" / "VERSION", sites[0]]


def test_pair_doctor_detects_tampered_version(tmp_path, tmp_path_factory, monkeypatch):
    pack = _real_pack(tmp_path_factory)
    tampered = tmp_path / "tampered-pack"
    shutil.copytree(pack, tampered, symlinks=True)
    version_files = _daemon_version_files(tampered)
    for path in version_files:
        assert path.read_text(encoding="utf-8") != "9.9.9\n"
        path.write_text("9.9.9\n", encoding="utf-8")
    checks = _run_daemon(tampered, tmp_path / "inst", monkeypatch)
    # 前置：竄改確實到達 daemon 的版本來源（只改 py/VERSION 時 daemon 仍回報原版本，下面兩項斷言會因此誤判）。
    health = checks["_health"]
    assert health["version"] == "9.9.9", f"daemon 必須回報被竄改的版本：{health}"
    loaded = (Path(str(health["code_path"])).parent / "VERSION").resolve()
    assert loaded in {path.resolve() for path in version_files}, f"daemon 讀的 VERSION 不在被竄改的檔案內：{health}"
    pairing = checks["version_pairing"]
    assert pairing["ok"] is not True, pairing
    assert "daemon_version" in (pairing.get("mismatches") or []), pairing
