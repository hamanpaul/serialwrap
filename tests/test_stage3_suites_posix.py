# tests/test_stage3_suites_posix.py
"""P9-T5B 子 PR 5B-1：以真實 ``PosixProbe`` 驗 L1.5 adapter 的 leaked-daemon 掃描。

依 plan 10 Task 5B 的 5B-1 測試表 ``test_l15_real_probe_detects_leaked_daemon``：func-test 結束後若仍有以
``side.daemon_exe`` 啟動、尚未結束的程序，該側必須 ``INFRA_ERROR`` 並在 notes 記 ``leaked daemon``。

測試自己啟動一個 sleep 子程序，命令列帶 ``side.daemon_exe`` 的絕對路徑（``PosixProbe.pids_by_exe`` 會比對
cmdline 的絕對路徑參數），模擬 func-test 留下的 daemon；結束時一律 kill 並 wait，0 殘留。

一般使用者 session 常有同 uid 但不可 dump 的程序（``systemd --user``、``gpg-agent``、``ssh-agent``），
``PosixProbe`` 對它們讀不到 exe 時整體回 None（T4 的 fail-closed 設計）。為了讓本測試在任何主機上都能判定，
以 ``_ScopedProbe`` 把 procfs 根目錄縮到只含受測子程序的 symlink（指向真實 ``/proc/<pid>``）；比對邏輯仍是
真實的 ``PosixProbe.pids_by_exe``。
"""
from __future__ import annotations

import importlib
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

import fakes_suites as fs
from tools.stage3 import release_check

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

NOW = "2026-12-01T00:00:00+00:00"


def _suites():
    return importlib.import_module("tools.stage3.suites")


class _ScopedProbe(release_check.PosixProbe):
    """只掃描指定 pid 的 PosixProbe；每個 pid 是指向真實 /proc/<pid> 的 symlink。"""

    def __init__(self, root: Path) -> None:
        super().__init__()
        self._PROC_ROOT = str(root)


def _run(m, side, inst, runner, probe):
    return _suites().run_side(m, side, inst, run=runner, spawn=runner.spawn, now=lambda: NOW, probe=probe)


@pytest.mark.parametrize("link_kind", ["bridge-outside", "run-other-case", "manifest", "case"])
@pytest.mark.parametrize("verdict", ["FAIL", "PASS"])
def test_l15_result_evidence_rejects_symlink_paths(tmp_path: Path, link_kind: str, verdict: str):
    """Per-result evidence must not cross a symlink, even when resolve() lands inside report_dir."""
    repo = tmp_path / "repo"
    _, m = fs.l15_manifest(repo, case_ids=(fs.PLAIN_CASE,))
    side = next(item for item in m.sides if item.label == "A")
    ft = fs.FunctestFake(repo)
    ft.set(fs.PLAIN_CASE, verdict=verdict, rc=1 if verdict == "FAIL" else 0, complete=verdict == "PASS")
    runner = fs.SuitesRunner(ft)
    inst = fs.make_instance(m, side, round=1, base_dir=tmp_path / "out")
    def invoke(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        result = runner(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        root_report = Path(next(argv[i + 1] for i, token in enumerate(argv) if token == "--report-dir"))
        if "--case" not in argv:
            return result
        case_dir = root_report / fs.PLAIN_CASE
        bridge_dir = case_dir / "bridge"
        run_dir = bridge_dir / "0"
        if link_kind == "bridge-outside":
            target = tmp_path / "outside-bridge"
            bridge_dir.rename(target)
            bridge_dir.symlink_to(target, target_is_directory=True)
        elif link_kind == "run-other-case":
            target = root_report / "another-case" / "bridge" / "0"
            target.parent.mkdir(parents=True)
            shutil.copytree(run_dir, target)
            shutil.rmtree(run_dir)
            run_dir.symlink_to(target, target_is_directory=True)
        elif link_kind == "manifest":
            target = tmp_path / "outside-manifest.json"
            shutil.copy2(run_dir / "manifest.json", target)
            (run_dir / "manifest.json").unlink()
            (run_dir / "manifest.json").symlink_to(target)
        else:
            target = tmp_path / "outside-case"
            case_dir.rename(target)
            case_dir.symlink_to(target, target_is_directory=True)
        return result

    result = _suites().run_side(
        m, side, inst, run=invoke, spawn=runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    evidence_note = "func-test FAIL evidence is not verifiable" if verdict == "FAIL" else "func-test PASS evidence is not verifiable"
    assert any(evidence_note in str(note) for note in result.notes), result.notes


def test_l15_real_probe_detects_leaked_daemon(tmp_path: Path):
    repo = tmp_path / "repo"
    _, m = fs.l15_manifest(repo, case_ids=(fs.PLAIN_CASE,))
    side = next(item for item in m.sides if item.label == "B")
    proc_root = tmp_path / "proc"
    proc_root.mkdir()
    probe = _ScopedProbe(proc_root)

    leaked = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)", str(side.daemon_exe)],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        (proc_root / str(leaked.pid)).symlink_to(f"/proc/{leaked.pid}", target_is_directory=True)
        deadline = time.monotonic() + 10
        while leaked.pid not in (probe.pids_by_exe([str(side.daemon_exe)]) or ()):
            assert time.monotonic() < deadline, "子程序未出現在 procfs 掃描結果"
            time.sleep(0.05)
        ft = fs.FunctestFake(repo)
        runner = fs.SuitesRunner(ft)
        inst = fs.make_instance(m, side, round=1, base_dir=tmp_path / "out")
        result = _run(m, side, inst, runner, probe)
        assert result.status == "INFRA_ERROR"
        assert any("leaked daemon" in str(note) and "unknown" not in str(note) for note in result.notes)
    finally:
        leaked.kill()
        leaked.wait(timeout=10)

    assert leaked.poll() is not None
    (proc_root / str(leaked.pid)).unlink()
    assert probe.pids_by_exe([str(side.daemon_exe)]) == ()
    ft = fs.FunctestFake(repo)
    runner = fs.SuitesRunner(ft)
    inst = fs.make_instance(m, side, round=2, base_dir=tmp_path / "out")
    result = _run(m, side, inst, runner, probe)
    assert not any("leaked daemon" in str(note) for note in result.notes), result.notes
    assert result.status == "PASS", result.notes
