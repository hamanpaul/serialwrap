# tests/test_stage3_dut_state_posix.py
"""P9-T5 POSIX 專屬行為：/tmp 暫存 RUN_DIR（AF_UNIX 路徑上限）、run-dir.txt 記錄、權限與 symlink。

自 test_stage3_dut_state.py 分出：core_portable 檔內不得含平台 skip（tests/test_resource_markers.py 稽核）。
依 2026-12-01 編排者裁決「T5（乾淨 DUT 狀態與實例隔離）設計對照」第 9 項：記錄檔內容必須等於 env 的
RUN_DIR；記錄檔不見而 RUN_DIR 仍在時回 `run dir cleanup failed`；實例根目錄權限 0700。
`tools.stage3.dut_state` 一律在函式內延遲 import。
"""
from __future__ import annotations

import importlib
import os
import stat
from pathlib import Path
from typing import Any

import pytest

import stage3_fakes as fakes
from tools.stage3 import ab_manifest
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]


def _dut() -> Any:
    return importlib.import_module("tools.stage3.dut_state")


def _load(tmp_path: Path, **overrides: Any) -> Any:
    path = fakes.write_ab_manifest(tmp_path, **overrides)
    for name in ("ab_manifest.schema.json", "stage3_trusted_pair_map.schema.json"):
        target = tmp_path / "tests" / "acceptance" / name
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((REPO_ROOT / "tests" / "acceptance" / name).read_bytes())
    return ab_manifest.load_manifest(path, repo_root=tmp_path)


def _fresh(m: Any, tmp_path: Path, *, side: int = 0) -> Any:
    return _dut().fresh_instance(m, m.sides[side], round=1, base_dir=tmp_path / "out", base_env={})


@pytest.fixture
def instances():
    items: list[Any] = []
    yield items
    for inst in items:
        _dut().cleanup_instance(inst)


def _record(inst: Any) -> Path:
    return inst.root / "run-dir.txt"


# ---------------------------------------------------------------- plan 列出的測試與 p9a 移植


def test_cleanup_removes_tmp_run_dir(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(_record(inst).read_text(encoding="utf-8").strip())
    assert run_dir == Path(inst.env["SERIALWRAP_RUN_DIR"])
    assert run_dir.is_dir()
    assert _dut().cleanup_instance(inst) == []
    assert not run_dir.exists()


def test_cleanup_refuses_tampered_record(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    genuine = _record(inst).read_text(encoding="utf-8")
    victim = tmp_path / "victim"
    victim.mkdir()
    _record(inst).write_text(f"{victim}\n", encoding="utf-8")
    assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
    assert victim.is_dir()
    _record(inst).write_text(genuine, encoding="utf-8")   # 還原，讓 fixture 清除真正的暫存目錄


def test_cleanup_reports_undecodable_record(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    genuine = _record(inst).read_text(encoding="utf-8")
    _record(inst).write_bytes(b"\xff\xfe\x00corrupt")
    assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
    _record(inst).write_text(genuine, encoding="utf-8")


def test_leftover_dangling_state_symlink_detected(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    os.symlink(tmp_path / "nowhere.json", inst.root / "state" / "state.json")
    clock = fakes.FakeClock()
    assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == ["state.json present"]


def test_unsearchable_polluted_state_directory_is_unreadable(tmp_path, instances):
    """實際不可搜尋的 state 目錄不能把污染狀態誤判為不存在。"""
    if os.geteuid() == 0:
        pytest.skip("root 可越過 chmod 000，無法驗證目錄搜尋權限")
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    state_dir = inst.root / "state"
    (state_dir / "state.json").write_text(
        '{"bindings":{"COM0":{"device":"/tmp/contaminated"}}}', encoding="utf-8")
    os.chmod(state_dir, 0)
    try:
        clock = fakes.FakeClock()
        assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == ["state unreadable"]
    finally:
        os.chmod(state_dir, 0o700)


# ---------------------------------------------------------------- 裁決 9：cleanup 語意


def test_cleanup_refuses_other_instance_run_dir(tmp_path, instances):
    """記錄檔被改成另一個合法的 /tmp/sw-ab-* 目錄時，不得刪掉別的實例的 RUN_DIR。"""
    m = _load(tmp_path)
    a = _fresh(m, tmp_path, side=0)
    b = _fresh(m, tmp_path, side=1)
    instances.extend([a, b])
    genuine_a = _record(a).read_text(encoding="utf-8")
    b_run = Path(b.env["SERIALWRAP_RUN_DIR"])
    _record(a).write_text(f"{b_run}\n", encoding="utf-8")
    assert _dut().cleanup_instance(a) == ["run dir cleanup failed"]
    assert b_run.is_dir()
    _record(a).write_text(genuine_a, encoding="utf-8")
    assert _dut().cleanup_instance(b) == []       # 正向對照
    assert not b_run.exists()


def test_cleanup_missing_record_with_live_tmp_run_dir_fails(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    genuine = _record(inst).read_text(encoding="utf-8")
    _record(inst).unlink()
    assert Path(inst.env["SERIALWRAP_RUN_DIR"]).is_dir()
    assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
    _record(inst).write_text(genuine, encoding="utf-8")


def test_cleanup_is_idempotent(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    assert _dut().cleanup_instance(inst) == []
    assert _dut().cleanup_instance(inst) == []


def test_cleanup_refuses_symlinked_record_target(tmp_path, instances):
    """記錄檔指向符合 /tmp/sw-ab-* 形狀、實際是 symlink 的路徑時，不得跟著 symlink 刪除。"""
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    genuine = _record(inst).read_text(encoding="utf-8")
    victim = tmp_path / "victim"
    victim.mkdir()
    (victim / "keep.txt").write_text("keep", encoding="utf-8")
    link = Path("/tmp") / f"sw-ab-t5-link-{os.getpid()}"
    if link.is_symlink() or link.exists():
        link.unlink()
    link.symlink_to(victim, target_is_directory=True)
    try:
        _record(inst).write_text(f"{link}\n", encoding="utf-8")
        assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
        assert (victim / "keep.txt").read_text(encoding="utf-8") == "keep"
    finally:
        if link.is_symlink():
            link.unlink()
        _record(inst).write_text(genuine, encoding="utf-8")


# ---------------------------------------------------------------- 權限、長度與失敗清理


def test_tmp_run_dir_is_private_and_short(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    assert run_dir.parent == Path("/tmp")
    assert run_dir.name.startswith("sw-ab-")
    assert stat.S_IMODE(run_dir.stat().st_mode) == 0o700
    assert len(str(run_dir / "serialwrapd.sock")) < 108


def test_instance_root_mode_0700(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    assert stat.S_IMODE(inst.root.stat().st_mode) == 0o700


def test_reused_root_dangling_symlink_rejected(tmp_path):
    m = _load(tmp_path)
    out = tmp_path / "out"
    out.mkdir()
    target = tmp_path / "elsewhere" / "r1-A"
    (out / "r1-A").symlink_to(target, target_is_directory=True)
    with pytest.raises(HarnessError) as caught:
        _fresh(m, tmp_path)
    assert caught.value.code == "HARNESS_DUT_NOT_CLEAN"
    assert not target.exists()


def test_failed_fresh_instance_removes_tmp_run_dir(tmp_path, monkeypatch):
    """profile 缺失使 fresh_instance 失敗時，已建立的 /tmp 暫存 RUN_DIR 必須清除。

    只追蹤本次呼叫經 `tempfile.mkdtemp` 建出的目錄，不比對整個 /tmp（避免受其他並行測試影響）。
    """
    import tempfile

    created: list[str] = []
    real_mkdtemp = tempfile.mkdtemp

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(path)
        return path

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    m = _load(tmp_path)
    (tmp_path / "profiles" / "default.yaml").unlink()
    with pytest.raises(HarnessError) as caught:
        _fresh(m, tmp_path)
    assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
    run_dirs = [path for path in created if Path(path).name.startswith("sw-ab-")]
    assert run_dirs, "fresh_instance 應以 tempfile.mkdtemp(prefix='sw-ab-', dir='/tmp') 建立 RUN_DIR"
    assert not any(Path(path).exists() for path in run_dirs)


def test_run_dir_branch_follows_host_not_manifest(tmp_path, instances):
    """RUN_DIR 是否放在 /tmp 由執行主機決定，不由 manifest 的 platform 決定。"""
    m = _load(tmp_path, platform="windows", stage="2.4")
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    assert Path(inst.env["SERIALWRAP_RUN_DIR"]).parent == Path("/tmp")
