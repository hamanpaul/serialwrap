# tests/test_stage3_dut_state_posix.py
"""P9-T5 POSIX 專屬行為：/tmp 暫存 RUN_DIR（AF_UNIX 路徑上限）、run-dir.txt 記錄、權限與 symlink。

自 test_stage3_dut_state.py 分出：core_portable 檔內不得含平台 skip（tests/test_resource_markers.py 稽核）。
依 2026-12-01 編排者裁決「T5（乾淨 DUT 狀態與實例隔離）設計對照」第 9 項：記錄檔內容必須等於 env 的
RUN_DIR；記錄檔不見而 RUN_DIR 仍在時回 `run dir cleanup failed`；實例根目錄權限 0700。
`tools.stage3.dut_state` 一律在函式內延遲 import。
"""
from __future__ import annotations

import importlib
import dataclasses
import os
import secrets
import shutil
import stat
from pathlib import Path
from types import MappingProxyType
from typing import Any

import pytest

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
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


def _inject_lstat_error(monkeypatch: Any, dut: Any, target: Path, error_type: type[OSError]) -> None:
    """只讓指定路徑的 lstat 失敗，其他測試與 pytest 路徑仍呼叫原函式。"""
    original = dut.os.lstat
    wanted = os.path.normcase(os.path.abspath(str(target)))

    def fail_target(path: Any, *args: Any, **kwargs: Any) -> Any:
        try:
            candidate = os.path.normcase(os.path.abspath(os.fspath(path)))
        except (TypeError, ValueError):
            candidate = None
        if candidate == wanted:
            raise error_type(f"injected {error_type.__name__}")
        return original(path, *args, **kwargs)

    monkeypatch.setattr(dut.os, "lstat", fail_target)


def _fail_fresh_after_run_dir(
    monkeypatch: Any,
    dut: Any,
    replace_run_dir: Any,
) -> list[Path]:
    """在 RUN_DIR 建立後替換路徑，再注入 profile 複製失敗。"""
    import tempfile

    created: list[Path] = []
    real_mkdtemp = tempfile.mkdtemp

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(Path(path))
        return path

    def fail_copy_profiles(m: Any, destination: Path) -> None:
        assert len(created) == 1
        replace_run_dir(created[0])
        raise HarnessError("HARNESS_MANIFEST_DRIFT", "injected profile copy failure")

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    monkeypatch.setattr(dut, "_copy_profiles", fail_copy_profiles)
    return created


def _remove_owned_path(path: Path, rmtree: Any) -> None:
    """只移除本測試追蹤建立的路徑，不跟隨 symlink。"""
    try:
        metadata = os.lstat(str(path))
    except FileNotFoundError:
        return
    if stat.S_ISDIR(metadata.st_mode):
        rmtree(path)
    else:
        path.unlink()


_DEEP_LEVELS = 1100
_DEEP_NAME = "d"
_DIR_FLAGS = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0)


def _make_deep_tree(
    root: Path, *, levels: int = _DEEP_LEVELS, leaf: str | None = None, target: Path | None = None,
) -> None:
    """以目錄 fd 逐層建立深樹，不組合超過 PATH_MAX 的路徑字串。"""
    fd = os.open(str(root), _DIR_FLAGS)
    try:
        for _ in range(levels):
            os.mkdir(_DEEP_NAME, dir_fd=fd)
            child_fd = os.open(_DEEP_NAME, _DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = child_fd
        if leaf == "file":
            leaf_fd = os.open("leaf", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=fd)
            os.close(leaf_fd)
        elif leaf == "symlink":
            assert target is not None
            os.symlink(str(target), "external", dir_fd=fd)
        elif leaf is not None:
            raise AssertionError(f"unsupported deep tree leaf: {leaf}")
    finally:
        os.close(fd)


def _remove_deep_tree(root: Path) -> None:
    """只清理由本測試建立的單鏈深樹，採 fd 與明確迴圈，不呼叫遞迴清理。"""
    try:
        fd = os.open(str(root), _DIR_FLAGS)
    except FileNotFoundError:
        return

    depth = 0
    while True:
        try:
            child_fd = os.open(_DEEP_NAME, _DIR_FLAGS, dir_fd=fd)
        except FileNotFoundError:
            break
        os.close(fd)
        fd = child_fd
        depth += 1

    with os.scandir(fd) as entries:
        leaves = list(entries)
    for entry in leaves:
        if entry.is_dir(follow_symlinks=False):
            raise AssertionError("test cleanup encountered an unexpected directory")
        os.unlink(entry.name, dir_fd=fd)
    os.close(fd)

    for level in reversed(range(depth)):
        parent_fd = os.open(str(root), _DIR_FLAGS)
        try:
            for _ in range(level):
                child_fd = os.open(_DEEP_NAME, _DIR_FLAGS, dir_fd=parent_fd)
                os.close(parent_fd)
                parent_fd = child_fd
            os.rmdir(_DEEP_NAME, dir_fd=parent_fd)
        finally:
            os.close(parent_fd)
    os.rmdir(root)


def _open_fd_names() -> set[str]:
    """取得本程序目前開啟的 fd 名稱；舊系統依序回退到 /dev/fd。"""
    for path in ("/proc/self/fd", "/dev/fd"):
        try:
            return set(os.listdir(path))
        except FileNotFoundError:
            continue
    raise AssertionError("本機沒有可列舉的程序 fd 目錄")


def _close_new_fds(before: set[str]) -> None:
    """紅燈時回收受測函式遺留的 fd，避免污染後續測試。"""
    for name in _open_fd_names() - before:
        try:
            os.close(int(name))
        except OSError:
            pass


def _force_rmtree_recursion(monkeypatch: Any, dut: Any, target: Path) -> None:
    """固定觸發 shutil.rmtree 的遞迴失敗分支，避免依賴執行期遞迴細節。"""
    wanted = os.path.normcase(os.path.abspath(str(target)))
    original = dut.shutil.rmtree

    def fail_deep_target(path: Any, *args: Any, **kwargs: Any) -> None:
        candidate = os.path.normcase(os.path.abspath(os.fspath(path)))
        if candidate == wanted:
            raise RecursionError("injected deep rmtree failure")
        original(path, *args, **kwargs)

    monkeypatch.setattr(dut.shutil, "rmtree", fail_deep_target)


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
    _record(inst).write_text(str(victim), encoding="utf-8")
    assert _record(inst).read_text(encoding="utf-8") == str(victim)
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
    a_run = Path(a.env["SERIALWRAP_RUN_DIR"])
    b_run = Path(b.env["SERIALWRAP_RUN_DIR"])
    try:
        assert b_run.parent == Path("/tmp") and b_run.name.startswith("sw-ab-")
        assert b_run.is_dir()
        (b_run / "preserve.txt").write_text("B stays intact", encoding="utf-8")
        before = [
            (path.relative_to(b_run).as_posix(), path.is_dir(), path.read_bytes() if path.is_file() else None)
            for path in sorted(b_run.rglob("*"))
        ]
        _record(a).write_text(str(b_run), encoding="utf-8")
        assert _record(a).read_text(encoding="utf-8") == str(b_run)
        cleanup_result = _dut().cleanup_instance(a)
        assert b_run.is_dir()
        after = [
            (path.relative_to(b_run).as_posix(), path.is_dir(), path.read_bytes() if path.is_file() else None)
            for path in sorted(b_run.rglob("*"))
        ]
        assert after == before
        assert cleanup_result == ["run dir cleanup failed"]
        _record(a).write_text(genuine_a, encoding="utf-8")
        assert _dut().cleanup_instance(b) == []       # 正向對照
        assert not b_run.exists()
    finally:
        _record(a).write_text(genuine_a, encoding="utf-8")
        _remove_owned_path(a_run, shutil.rmtree)
        _remove_owned_path(b_run, shutil.rmtree)


def test_r4_cleanup_refuses_replaced_real_run_dir(tmp_path, instances):
    """即使替代路徑也是合法真目錄，也不得刪除另一個實例的目錄。"""
    m = _load(tmp_path)
    a = _fresh(m, tmp_path, side=0)
    b = _fresh(m, tmp_path, side=1)
    instances.extend([a, b])
    a_run = Path(a.env["SERIALWRAP_RUN_DIR"])
    b_run = Path(b.env["SERIALWRAP_RUN_DIR"])
    original_a_record = _record(a).read_text(encoding="utf-8")
    original_a_env_path = a.env["SERIALWRAP_RUN_DIR"]
    moved_a = tmp_path / "moved-original-a"
    assert original_a_record == str(a_run) == original_a_env_path
    (a_run / "original.txt").write_text("original A", encoding="utf-8")
    (b_run / "preserve.txt").write_text("replacement B", encoding="utf-8")
    (b_run / "nested").mkdir()
    (b_run / "nested" / "keep.bin").write_bytes(b"B data")

    def snapshot(root: Path) -> dict[str, bytes | None]:
        return {
            path.relative_to(root).as_posix(): path.read_bytes() if path.is_file() else None
            for path in sorted(root.rglob("*"))
        }

    before_b = snapshot(b_run)
    try:
        a_run.rename(moved_a)
        b_run.rename(a_run)

        cleanup_result = _dut().cleanup_instance(a)
        assert a_run.is_dir()
        assert snapshot(a_run) == before_b
        assert moved_a.is_dir()
        assert (moved_a / "original.txt").read_text(encoding="utf-8") == "original A"
        assert cleanup_result == ["run dir cleanup failed"]
        assert _record(a).read_text(encoding="utf-8") == original_a_record
        assert a.env["SERIALWRAP_RUN_DIR"] == original_a_env_path
    finally:
        _remove_owned_path(a_run, shutil.rmtree)
        _remove_owned_path(moved_a, shutil.rmtree)


def test_r4_cleanup_refuses_instance_without_run_dir_identity(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    replacement = dataclasses.replace(inst)
    # 以 object.__setattr__ 讓此反例在新增欄位前也能先執行並確認紅燈。
    object.__setattr__(replacement, "run_dir_identity", None)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])

    assert run_dir.is_dir()
    cleanup_result = _dut().cleanup_instance(replacement)
    assert run_dir.is_dir()
    assert cleanup_result == ["run dir cleanup failed"]


def test_r4_failed_fresh_instance_preserves_replaced_real_run_dir(tmp_path, monkeypatch):
    import tempfile

    dut = _dut()
    m = _load(tmp_path)
    replacement = Path(tempfile.mkdtemp(prefix="sw-ab-", dir="/tmp"))
    moved_original = tmp_path / "moved-original-run-dir"
    (replacement / "keep.txt").write_text("replacement data", encoding="utf-8")

    def replace_with_real_directory(run_dir: Path) -> None:
        run_dir.rename(moved_original)
        replacement.rename(run_dir)

    created = _fail_fresh_after_run_dir(monkeypatch, dut, replace_with_real_directory)
    try:
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert len(created) == 1 and created[0].is_dir()
        assert (created[0] / "keep.txt").read_text(encoding="utf-8") == "replacement data"
        assert moved_original.is_dir()
        assert "; run dir cleanup failed" in str(caught.value)
        assert isinstance(caught.value.__cause__, HarnessError)
        assert caught.value.__cause__.code == "HARNESS_MANIFEST_DRIFT"
    finally:
        monkeypatch.undo()
        for path in [*created, replacement, moved_original]:
            _remove_owned_path(path, shutil.rmtree)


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
    link: Path | None = None
    link_created = False
    for _ in range(8):
        candidate = Path("/tmp") / f"sw-ab-t5-link-{secrets.token_hex(8)}"
        try:
            os.symlink(str(victim), str(candidate), target_is_directory=True)
        except FileExistsError:
            continue
        link = candidate
        link_created = True
        break
    assert link_created and link is not None, "無法配置本測試專用的 symlink 名稱"
    monitor = pytest.MonkeyPatch()
    try:
        replacement = dataclasses.replace(
            inst,
            env=MappingProxyType({**inst.env, "SERIALWRAP_RUN_DIR": str(link)}),
        )
        removed: list[str] = []
        dut = _dut()
        real_rmtree = shutil.rmtree

        def tracking_rmtree(path: Any, *args: Any, **kwargs: Any) -> Any:
            removed.append(os.path.abspath(os.fspath(path)))
            return real_rmtree(path, *args, **kwargs)

        monitor.setattr(dut.shutil, "rmtree", tracking_rmtree)
        _record(inst).write_text(str(link), encoding="utf-8")
        assert _record(inst).read_text(encoding="utf-8") == replacement.env["SERIALWRAP_RUN_DIR"]
        assert dut.cleanup_instance(replacement) == ["run dir cleanup failed"]
        assert (victim / "keep.txt").read_text(encoding="utf-8") == "keep"
        assert link.is_symlink(), "拒絕清理時應保留測試建立的 symlink"
        assert os.path.abspath(str(link)) not in removed
        assert os.path.abspath(str(victim)) not in removed
    finally:
        monitor.undo()
        if link_created and link is not None and link.is_symlink():
            link.unlink()
        _record(inst).write_text(genuine, encoding="utf-8")


def test_cleanup_record_lstat_error_is_failure(tmp_path, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    record = _record(inst)
    # 記錄確實存在，但目標已不存在；不可把無法查詢記錄誤當成可重入清理。
    shutil.rmtree(run_dir)
    _inject_lstat_error(monkeypatch, _dut(), record, PermissionError)
    try:
        assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
    finally:
        monkeypatch.undo()
        _remove_owned_path(run_dir, shutil.rmtree)


def test_cleanup_missing_record_run_dir_lstat_error_is_failure(tmp_path, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    record = _record(inst)
    genuine = record.read_text(encoding="utf-8")
    record.unlink()
    _inject_lstat_error(monkeypatch, _dut(), run_dir, PermissionError)
    try:
        assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
    finally:
        monkeypatch.undo()
        record.write_text(genuine, encoding="utf-8")
        _remove_owned_path(run_dir, shutil.rmtree)


def test_cleanup_target_lstat_error_is_failure_and_preserves_target(tmp_path, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    assert run_dir.is_dir()
    _inject_lstat_error(monkeypatch, _dut(), run_dir, PermissionError)
    try:
        assert _dut().cleanup_instance(inst) == ["run dir cleanup failed"]
        assert run_dir.is_dir()
    finally:
        monkeypatch.undo()
        _remove_owned_path(run_dir, shutil.rmtree)


def test_fresh_instance_reports_run_dir_rmtree_failure(tmp_path, monkeypatch):
    import tempfile

    created: list[Path] = []
    real_mkdtemp = tempfile.mkdtemp
    real_rmtree = shutil.rmtree

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(Path(path))
        return path

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    m = _load(tmp_path)
    (tmp_path / "profiles" / "default.yaml").unlink()

    def fail_created_path(path: Any, *args: Any, **kwargs: Any) -> Any:
        candidate = Path(path)
        if candidate in created:
            raise OSError("injected run-dir rmtree failure")
        return real_rmtree(path, *args, **kwargs)

    monkeypatch.setattr(_dut().shutil, "rmtree", fail_created_path)
    try:
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert "; run dir cleanup failed" in str(caught.value)
        assert isinstance(caught.value.__cause__, HarnessError)
        assert caught.value.__cause__.code == "HARNESS_MANIFEST_DRIFT"
        assert created and all(path.is_dir() for path in created)
    finally:
        monkeypatch.undo()
        for path in created:
            _remove_owned_path(path, real_rmtree)


def test_fresh_instance_reports_symlink_replacement_cleanup_failure(tmp_path, monkeypatch):
    dut = _dut()
    m = _load(tmp_path)
    private = tmp_path / "moved-run-dir"

    def replace_with_symlink(run_dir: Path) -> None:
        run_dir.rename(private)
        (private / "keep.txt").write_text("private data", encoding="utf-8")
        os.symlink(str(private), str(run_dir), target_is_directory=True)

    created = _fail_fresh_after_run_dir(monkeypatch, dut, replace_with_symlink)
    try:
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert "; run dir cleanup failed" in str(caught.value)
        assert isinstance(caught.value.__cause__, HarnessError)
        assert caught.value.__cause__.code == "HARNESS_MANIFEST_DRIFT"
        assert len(created) == 1 and created[0].is_symlink()
        assert (private / "keep.txt").read_text(encoding="utf-8") == "private data"
    finally:
        monkeypatch.undo()
        for path in created:
            _remove_owned_path(path, shutil.rmtree)
        _remove_owned_path(private, shutil.rmtree)


def test_fresh_instance_reports_regular_file_replacement_cleanup_failure(tmp_path, monkeypatch):
    dut = _dut()
    m = _load(tmp_path)

    def replace_with_file(run_dir: Path) -> None:
        run_dir.rmdir()
        run_dir.write_text("preserve this file", encoding="utf-8")

    created = _fail_fresh_after_run_dir(monkeypatch, dut, replace_with_file)
    try:
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert "; run dir cleanup failed" in str(caught.value)
        assert isinstance(caught.value.__cause__, HarnessError)
        assert caught.value.__cause__.code == "HARNESS_MANIFEST_DRIFT"
        assert len(created) == 1 and created[0].is_file()
        assert created[0].read_text(encoding="utf-8") == "preserve this file"
    finally:
        monkeypatch.undo()
        for path in created:
            _remove_owned_path(path, shutil.rmtree)


def test_fresh_instance_accepts_missing_run_dir_during_failure_cleanup(tmp_path, monkeypatch):
    dut = _dut()
    m = _load(tmp_path)

    def remove_run_dir(run_dir: Path) -> None:
        run_dir.rmdir()

    created = _fail_fresh_after_run_dir(monkeypatch, dut, remove_run_dir)
    try:
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert "; run dir cleanup failed" not in str(caught.value)
        assert len(created) == 1 and not os.path.lexists(str(created[0]))
    finally:
        monkeypatch.undo()
        for path in created:
            _remove_owned_path(path, shutil.rmtree)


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


def test_reused_root_dangling_symlink_rejected(tmp_path, monkeypatch):
    import tempfile

    created: list[Path] = []
    real_mkdtemp = tempfile.mkdtemp

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(Path(path))
        return path

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    try:
        m = _load(tmp_path)
        out = tmp_path / "out"
        out.mkdir()
        target = tmp_path / "elsewhere" / "r1-A"
        (out / "r1-A").symlink_to(target, target_is_directory=True)
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_DUT_NOT_CLEAN"
        assert not target.exists()
    finally:
        for path in created:
            if path.name.startswith("sw-ab-"):
                _remove_owned_path(path, shutil.rmtree)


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
    try:
        m = _load(tmp_path)
        (tmp_path / "profiles" / "default.yaml").unlink()
        with pytest.raises(HarnessError) as caught:
            _fresh(m, tmp_path)
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        run_dirs = [path for path in created if Path(path).name.startswith("sw-ab-")]
        assert run_dirs, "fresh_instance 應以 tempfile.mkdtemp(prefix='sw-ab-', dir='/tmp') 建立 RUN_DIR"
        assert not any(Path(path).exists() for path in run_dirs)
    finally:
        for path in created:
            if Path(path).name.startswith("sw-ab-"):
                _remove_owned_path(Path(path), shutil.rmtree)


def test_run_dir_branch_follows_host_not_manifest(tmp_path, instances, monkeypatch):
    """RUN_DIR 是否放在 /tmp 由執行主機決定，不由 manifest 的 platform 決定。"""
    import tempfile

    created: list[Path] = []
    real_mkdtemp = tempfile.mkdtemp

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(Path(path))
        return path

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    try:
        m = _load(tmp_path, platform="windows", stage="2.4")
        inst = _fresh(m, tmp_path)
        instances.append(inst)
        assert Path(inst.env["SERIALWRAP_RUN_DIR"]).parent == Path("/tmp")
    finally:
        for path in created:
            if path.name.startswith("sw-ab-"):
                _remove_owned_path(path, shutil.rmtree)


# ---------------------------------------------------------------- R7-01：深層 WAL 與 RUN_DIR


def test_l15_deep_wal_file_is_not_empty_without_recursion_error(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    wal = inst.root / "wal"
    _make_deep_tree(wal, leaf="file")
    try:
        clock = fakes.FakeClock()
        assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == ["wal not empty"]
    finally:
        _remove_deep_tree(wal)


def test_l15_deep_empty_wal_is_clean(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    wal = inst.root / "wal"
    _make_deep_tree(wal)
    try:
        clock = fakes.FakeClock()
        assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == []
    finally:
        _remove_deep_tree(wal)


def test_cleanup_removes_deep_run_dir_tree_after_rmtree_recursion_error(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    _make_deep_tree(run_dir)
    _force_rmtree_recursion(monkeypatch, _dut(), run_dir)
    try:
        assert _dut().cleanup_instance(inst) == []
        assert not os.path.lexists(str(run_dir))
    finally:
        _remove_deep_tree(run_dir)


def test_cleanup_deep_run_dir_does_not_follow_bottom_symlink(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    private = tmp_path / "private-target"
    private.mkdir()
    (private / "keep.txt").write_text("preserve", encoding="utf-8")
    _make_deep_tree(run_dir, leaf="symlink", target=private)
    _force_rmtree_recursion(monkeypatch, _dut(), run_dir)
    try:
        assert _dut().cleanup_instance(inst) == []
        assert not os.path.lexists(str(run_dir))
        assert private.is_dir()
        assert (private / "keep.txt").read_text(encoding="utf-8") == "preserve"
    finally:
        _remove_deep_tree(run_dir)


def test_cleanup_reports_iterative_removal_oserror(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    _make_deep_tree(run_dir, leaf="file")
    dut = _dut()
    _force_rmtree_recursion(monkeypatch, dut, run_dir)
    original_unlink = dut.os.unlink

    def fail_leaf(path: Any, *args: Any, **kwargs: Any) -> None:
        if path == "leaf":
            raise OSError("injected iterative unlink failure")
        original_unlink(path, *args, **kwargs)

    try:
        with monkeypatch.context() as item_patch:
            item_patch.setattr(dut.os, "unlink", fail_leaf)
            assert dut.cleanup_instance(inst) == ["run dir cleanup failed"]
    finally:
        _remove_deep_tree(run_dir)


def test_deep_wal_walk_error_closes_all_owned_fds(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    wal = inst.root / "wal"
    levels = 130
    _make_deep_tree(wal, levels=levels)
    target = wal.joinpath(*([_DEEP_NAME] * levels))
    dut = _dut()
    original_scandir = dut.os.scandir
    wanted = os.path.normcase(os.path.abspath(str(target)))

    def fail_deep_scan(path: Any, *args: Any, **kwargs: Any) -> Any:
        try:
            candidate = os.path.normcase(os.path.abspath(os.fspath(path)))
        except (TypeError, ValueError):
            candidate = None
        if candidate == wanted:
            raise PermissionError("injected deep WAL enumeration failure")
        return original_scandir(path, *args, **kwargs)

    before = _open_fd_names()
    try:
        with monkeypatch.context() as item_patch:
            item_patch.setattr(dut.os, "scandir", fail_deep_scan)
            assert dut._verify_l15(inst) == ["wal unreadable"]
        assert _open_fd_names() == before
    finally:
        _remove_deep_tree(wal)
        _close_new_fds(before)


def test_deep_cleanup_error_closes_all_owned_fds_and_preserves_symlink_target(
    tmp_path, instances, monkeypatch,
):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    private = tmp_path / "deep-cleanup-private"
    private.mkdir()
    (private / "keep.txt").write_text("preserve", encoding="utf-8")
    levels = 130
    _make_deep_tree(run_dir, levels=levels, leaf="symlink", target=private)
    dut = _dut()
    _force_rmtree_recursion(monkeypatch, dut, run_dir)
    original_unlink = dut.os.unlink

    def fail_external_link(path: Any, *args: Any, **kwargs: Any) -> Any:
        if path == "external":
            raise OSError("injected deep iterative unlink failure")
        return original_unlink(path, *args, **kwargs)

    before = _open_fd_names()
    try:
        with monkeypatch.context() as item_patch:
            item_patch.setattr(dut.os, "unlink", fail_external_link)
            assert dut.cleanup_instance(inst) == ["run dir cleanup failed"]
        assert private.is_dir()
        assert (private / "keep.txt").read_text(encoding="utf-8") == "preserve"
        assert _open_fd_names() == before
    finally:
        _remove_deep_tree(run_dir)
        _remove_owned_path(private, shutil.rmtree)
        _close_new_fds(before)


def test_deep_wal_walk_and_iterative_delete_leave_fd_set_unchanged(tmp_path):
    wal = tmp_path / "deep-wal-positive"
    wal.mkdir()
    _make_deep_tree(wal, levels=130)
    dut = _dut()
    before = _open_fd_names()
    try:
        assert dut._has_files(wal) is False
        assert _open_fd_names() == before
        dut._iterative_rmtree(wal)
        assert not os.path.lexists(str(wal))
        assert _open_fd_names() == before
    finally:
        _remove_deep_tree(wal)


def test_fresh_instance_uses_iterative_cleanup_after_rmtree_recursion_error(tmp_path, monkeypatch):
    import tempfile

    m = _load(tmp_path)
    dut = _dut()
    real_mkdtemp = tempfile.mkdtemp
    created: list[Path] = []

    def tracking_mkdtemp(*args: Any, **kwargs: Any) -> str:
        path = real_mkdtemp(*args, **kwargs)
        created.append(Path(path))
        return path

    def fail_copy_profiles(_manifest: Any, _destination: Path) -> None:
        assert len(created) == 1
        _make_deep_tree(created[0])
        raise HarnessError("HARNESS_MANIFEST_DRIFT", "injected profile copy failure")

    def fail_rmtree(_path: Any, *_args: Any, **_kwargs: Any) -> None:
        raise RecursionError("injected deep rmtree failure")

    monkeypatch.setattr(tempfile, "mkdtemp", tracking_mkdtemp)
    monkeypatch.setattr(dut, "_copy_profiles", fail_copy_profiles)
    monkeypatch.setattr(dut.shutil, "rmtree", fail_rmtree)
    try:
        with pytest.raises(HarnessError) as caught:
            dut.fresh_instance(m, m.sides[0], round=1, base_dir=tmp_path / "out", base_env={})
        assert caught.value.code == "HARNESS_MANIFEST_DRIFT"
        assert "run dir cleanup failed" not in str(caught.value)
        assert len(created) == 1 and not os.path.lexists(str(created[0]))
    finally:
        for path in created:
            _remove_deep_tree(path)


# ---------------------------------------------------------------- R7-03：RUN_DIR 的 dev/ 僅允許為空真目錄


def test_run_dir_dev_symlink_is_not_followed_during_cleanup(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    private = tmp_path / "private-dev-target"
    private.mkdir()
    (private / "keep.txt").write_text("preserve", encoding="utf-8")
    (run_dir / "dev").mkdir()
    os.symlink(str(private), run_dir / "dev" / "link")

    clock = fakes.FakeClock()
    assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == ["run dir not empty"]
    assert _dut().cleanup_instance(inst) == []
    assert private.is_dir() and (private / "keep.txt").read_text(encoding="utf-8") == "preserve"


def test_run_dir_dev_symlink_is_not_an_allowed_directory(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    private = tmp_path / "private-dev-target"
    private.mkdir()
    (private / "keep.txt").write_text("preserve", encoding="utf-8")
    os.symlink(str(private), run_dir / "dev")

    clock = fakes.FakeClock()
    assert _dut().verify_clean(m, inst, m.sides[0], clock=clock.now, sleep=clock.sleep) == ["run dir not empty"]
    assert _dut().cleanup_instance(inst) == []
    assert private.is_dir() and (private / "keep.txt").read_text(encoding="utf-8") == "preserve"


# ---------------------------------------------------------------- R9-01／R10-01：目錄 fd 的 close 回錯


class _FdLedger:
    """記錄受測模組經 os.open／os.dup 取得的 fd，抓出重複關閉與遺漏。

    `site` 指定在哪一種 close 注入一次「已實際釋放但回錯」：
    - `helper`：`_open_directory_from_fd` 逐層關閉上一段（直接或經一層收尾 helper）；
    - `frame`：stack frame 擁有的 fd（`_close_frame_fd`）；
    - `root`：走訪的根 fd，即本帳本第一個由 os.open 取得的 fd；
    - `scan`：走訪函式直接關閉的掃描用暫存 fd，不含根 fd 與 rmdir 用 fd；
    - `parent`：迭代刪除中作為 `os.rmdir(..., dir_fd=...)` 的 parent fd。
    重複關閉不會真的再關一次，避免誤關測試以外的 fd。
    """

    def __init__(self, monkeypatch: Any, dut: Any, site: str) -> None:
        import sys

        self.site = site
        self.live: set[int] = set()
        self.double_closed: list[int] = []
        self.injected = False
        self.first_opened: int | None = None
        self.rmdir_fds: set[int] = set()
        real_open, real_dup, real_close, real_rmdir = os.open, os.dup, os.close, os.rmdir
        walkers = {"_has_files", "_iterative_rmtree"}

        def ledger_open(*args: Any, **kwargs: Any) -> int:
            fd = real_open(*args, **kwargs)
            if self.first_opened is None:
                self.first_opened = fd
            self.live.add(fd)
            return fd

        def ledger_dup(fd: int) -> int:
            new_fd = real_dup(fd)
            self.live.add(new_fd)
            return new_fd

        def ledger_rmdir(path: Any, *args: Any, **kwargs: Any) -> None:
            dir_fd = kwargs.get("dir_fd")
            if dir_fd is not None:
                self.rmdir_fds.add(dir_fd)
            real_rmdir(path, *args, **kwargs)

        def matches(fd: int, callers: tuple[str, ...]) -> bool:
            if site == "helper":
                return "_open_directory_from_fd" in callers[:2]
            if site == "frame":
                return "_close_frame_fd" in callers[:2]
            if site == "root":
                return fd == self.first_opened
            direct = callers[0] == "_close_fd" and callers[1] in walkers
            if site == "scan":
                return direct and fd != self.first_opened and fd not in self.rmdir_fds
            if site == "parent":
                return direct and fd in self.rmdir_fds
            raise AssertionError(site)

        def ledger_close(fd: int) -> None:
            if fd not in self.live:
                self.double_closed.append(fd)
                return
            self.live.discard(fd)
            real_close(fd)
            caller = sys._getframe(1)
            outer = caller.f_back
            callers = (caller.f_code.co_name, outer.f_code.co_name if outer is not None else "")
            hit = not self.injected and matches(fd, callers)
            self.rmdir_fds.discard(fd)
            if hit:
                self.injected = True
                raise OSError(5, "injected close error after release")

        monkeypatch.setattr(dut.os, "open", ledger_open)
        monkeypatch.setattr(dut.os, "dup", ledger_dup)
        monkeypatch.setattr(dut.os, "close", ledger_close)
        monkeypatch.setattr(dut.os, "rmdir", ledger_rmdir)


def _assert_ledger_clean(ledger: _FdLedger) -> None:
    assert ledger.injected, f"site {ledger.site} 未被觸發"
    assert ledger.double_closed == []
    assert ledger.live == set()


def test_open_directory_close_error_is_reported_without_leak_or_double_close(tmp_path, monkeypatch):
    dut = _dut()
    base = tmp_path / "chain"
    (base / "a" / "b").mkdir(parents=True)
    root_fd = os.open(str(base), os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    result: Any = None
    try:
        with monkeypatch.context() as fd_patch:
            ledger = _FdLedger(fd_patch, dut, "helper")
            try:
                result = dut._open_directory_from_fd(root_fd, ("a", "b"))
            except OSError as exc:
                result = exc
        _assert_ledger_clean(ledger)
        assert isinstance(result, OSError)
    finally:
        if isinstance(result, int):
            os.close(result)
        os.close(root_fd)


@pytest.mark.parametrize("site", ["helper", "frame", "root", "scan"])
def test_deep_wal_walk_close_error_is_reported_without_leak_or_double_close(tmp_path, monkeypatch, site):
    dut = _dut()
    wal = tmp_path / "deep-wal-close-error"
    wal.mkdir()
    _make_deep_tree(wal, levels=130)
    try:
        with monkeypatch.context() as fd_patch:
            ledger = _FdLedger(fd_patch, dut, site)
            try:
                outcome: Any = dut._has_files(wal)
            except OSError as exc:
                outcome = exc
        _assert_ledger_clean(ledger)
        assert isinstance(outcome, OSError)
    finally:
        _remove_deep_tree(wal)


def test_l15_wal_close_error_reports_unreadable(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    wal = inst.root / "wal"
    _make_deep_tree(wal, levels=3)
    dut = _dut()
    try:
        with monkeypatch.context() as fd_patch:
            ledger = _FdLedger(fd_patch, dut, "helper")
            violations = dut._verify_l15(inst)
        _assert_ledger_clean(ledger)
        assert violations == ["wal unreadable"]
    finally:
        _remove_deep_tree(wal)


@pytest.mark.parametrize("site", ["helper", "frame", "root", "scan", "parent"])
def test_deep_iterative_delete_close_error_is_reported_without_leak_or_double_close(
    tmp_path, monkeypatch, site,
):
    dut = _dut()
    tree = tmp_path / "deep-delete-close-error"
    tree.mkdir()
    _make_deep_tree(tree, levels=130)
    try:
        with monkeypatch.context() as fd_patch:
            ledger = _FdLedger(fd_patch, dut, site)
            try:
                outcome: Any = dut._iterative_rmtree(tree)
            except OSError as exc:
                outcome = exc
        _assert_ledger_clean(ledger)
        assert isinstance(outcome, OSError)
    finally:
        if os.path.lexists(str(tree)):
            _remove_deep_tree(tree)


@pytest.mark.parametrize("site", ["helper", "parent"])
def test_cleanup_iterative_close_error_reports_cleanup_failed(tmp_path, instances, monkeypatch, site):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    _make_deep_tree(run_dir, levels=3)
    dut = _dut()
    try:
        with monkeypatch.context() as fd_patch:
            _force_rmtree_recursion(fd_patch, dut, run_dir)
            ledger = _FdLedger(fd_patch, dut, site)
            violations = dut.cleanup_instance(inst)
        _assert_ledger_clean(ledger)
        assert violations == ["run dir cleanup failed"]
        # 正向對照：移除注入後，同一實例可正常清理。
        assert dut.cleanup_instance(inst) == []
        assert not os.path.lexists(str(run_dir))
    finally:
        if os.path.lexists(str(run_dir)):
            _remove_owned_path(run_dir, shutil.rmtree)
