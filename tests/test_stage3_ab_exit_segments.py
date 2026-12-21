"""Stage 3 D-PR1（機制設計 r4 EL-6）：正式 runner 的各地點分段組合成出口（astra 第 1 輪 STAGE3-dab2638-1）。

以 ``fakes_suites`` 的假 repo（``fixture-small`` 分母）凍結一份小處置檔：全部 FULL，其中一個 bridge 案登記在 EL-2。
同一候選真跑兩次 ``ab_runner.run_ab``（EL-1、EL-2 各一段，manifest 以 ``execution_location`` 宣告地點），
再把兩份 ``ab-report.json`` 交給正式的出口組合入口 ``ab_verdict.assemble_exit_reports``。

- 單段的 runner verdict 不是出口 verdict：有「不屬本段」的列時，該段不判 PASS，也不記成比較器錯誤；
- 兩段都在 → 組合成出口 PASS，出口報告逐列列出分母並寫到指定路徑；
- 缺一段 → INCOMPLETE（``segment assembly: missing (row, side)``）；
- 兩段的候選不一致（B 候選 commit 或 B release manifest SHA 不同）→ INCOMPLETE（``segment assembly: segments disagree``）；
- 某段 runner 本身判 INFRA（真正的基礎設施問題）→ 出口沿用該 INFRA，不被「待組合」遮蓋、也不降成 INCOMPLETE。
"""

from __future__ import annotations

import dataclasses
import json
import os
import stat
from pathlib import Path
from typing import Any

import pytest

import fakes_disposition as fd
import fakes_suites
import stage3_fakes as fakes
from tools.stage3 import ab_manifest, ab_runner, ab_verdict, release_check
from tools.stage3 import disposition as disposition_mod

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

NOT_BEFORE = 123456
NON_ROOT = ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0)
EL2_CASE = fakes_suites.PLAIN_CASE
CONTRACT_REL = "contracts/stage3_case_disposition.yaml"
LOCK_REL = "tests/acceptance/stage3_required_cases.lock.json"
PENDING = ("INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE")


@pytest.fixture(autouse=True)
def _deterministic_harness(monkeypatch):
    """與 runner 測試相同：非 root 的 POSIX harness、固定 boot ticks。"""
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: NON_ROOT)
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: NOT_BEFORE)


@pytest.fixture(autouse=True)
def _yaml_parse_cache():
    with fakes_suites.yaml_parse_cache():
        yield


@pytest.fixture(autouse=True)
def _reclaim_test_run_dirs(monkeypatch):
    """只收拾本測試經由 ``dut_state`` 建立的 RUN_DIR（同一個 dev／inode、非 symlink）。"""
    import shutil
    import tempfile

    from tools.stage3 import dut_state

    created: list[tuple[str, int, int]] = []

    class _Recorder:
        def __getattr__(self, name: str) -> Any:
            return getattr(tempfile, name)

        def mkdtemp(self, *args: Any, **kwargs: Any) -> str:
            path = tempfile.mkdtemp(*args, **kwargs)
            metadata = os.lstat(path)
            created.append((path, metadata.st_dev, metadata.st_ino))
            return path

    monkeypatch.setattr(dut_state, "tempfile", _Recorder())
    yield
    for path, device, inode in created:
        try:
            metadata = os.lstat(path)
        except FileNotFoundError:
            continue
        if (stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode)
                and (metadata.st_dev, metadata.st_ino) == (device, inode)):
            shutil.rmtree(path, ignore_errors=True)


def _segment_env(root: Path, location: str, *, reverify: bool, **kwargs: Any) -> fakes_suites.AbEnv:
    """建一段的假 repo 與 manifest：凍結小處置檔（``EL2_CASE`` 登記在 EL-2），manifest 宣告本段地點。"""
    overrides: dict[str, Any] = {"reverify.enabled": reverify}
    if reverify:
        overrides["reverify.order"] = ["B", "A"]
    env = fakes_suites.ab_env(root, denominator="fixture-small", **overrides, **kwargs)
    repo = env.repo
    lock = json.loads((repo / LOCK_REL).read_text(encoding="utf-8"))
    rows = fd.rows_for(lock, overrides=[{**fd.full_row(fd.LINUX_L15, "linux", EL2_CASE), "execution_location": "EL-2"}])
    data = fd.write(repo / CONTRACT_REL, fd.document(rows, lock=lock))
    doc = json.loads(env.manifest.read_text(encoding="utf-8"))
    assert doc["exit_item_id"] == fd.LINUX_L15 and EL2_CASE in doc["case_ids"]
    doc["tools"].append({"path": CONTRACT_REL, "sha256": fd.sha256(data)})
    if location != fd.DEFAULT_LOCATION:
        doc["execution_location"] = location
    env.manifest.write_text(json.dumps(doc, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    m = ab_manifest.load_manifest(env.manifest, repo_root=repo)
    git = fakes_suites.GitSnapshot(repo, fakes_suites.repo_snapshot(repo), contract_revision=m.contract_revision,
                                   tool_revision=env.tool_revision)
    return dataclasses.replace(env, m=m, runner=fakes_suites.SuitesRunner(env.functest, git=git))


def _run_segment(root: Path, location: str, *, reverify: bool = False, **kwargs: Any) -> tuple[fakes_suites.AbEnv, Path]:
    env = _segment_env(root / location, location, reverify=reverify, **kwargs)
    clock = fakes.FakeClock()
    out_dir = root / f"out-{location}"
    with env.frozen_checks():
        result = ab_runner.run_ab(
            env.manifest, out_dir=out_dir, repo_root=env.repo, run=env.runner, spawn=env.runner.spawn,
            probe=fakes_suites.RecordingProbe(), clock=clock.now, sleep=clock.sleep, now=clock.iso,
        )
    assert result.report_path == out_dir / "ab-report.json"
    return env, result.report_path


def _report(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def _assemble(env: fakes_suites.AbEnv, reports: list[Path], out_path: Path | None = None) -> dict[str, Any]:
    lock = json.loads((env.repo / LOCK_REL).read_text(encoding="utf-8"))
    table = disposition_mod.load_disposition(env.repo / CONTRACT_REL, lock=lock)
    registered = ab_verdict.load_registered_changes(env.repo / env.m.allowed_differences.path)
    result = ab_verdict.assemble_exit_reports(
        fd.LINUX_L15, "linux", disposition=table, reports=reports, registered=registered, out_path=out_path,
    )
    assert ab_verdict.validate_exit_report(result, fd.LINUX_L15, "linux", disposition=table) == [], \
        "出口報告必須逐列列出分母（不縮）"
    return result


def _assembly_notes(result: dict[str, Any]) -> list[str]:
    return [str(note) for note in result["notes"] if str(note).startswith("segment assembly: ")]


def _tampered(path: Path, target: Path, key: str, value: str) -> Path:
    """另存一份 B 側列的 ``key`` 改為 ``value`` 的段報告（模擬另一個候選跑出的那一段）。"""
    doc = _report(path)
    for side in doc["sides"]:
        if side["label"] == "B":
            side[key] = value
    target.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    return target


@pytest.mark.parametrize("scenario", ["two_segments_pass", "missing_segment", "candidate_mismatch",
                                      "segment_run_infra"])
def test_formal_runner_segments_assemble_exit(tmp_path, scenario):
    """EL-6：正式 runner 的兩段報告經 ``assemble_exit_reports`` 組合；單段不判出口、也不是比較器錯誤。"""
    reverify = scenario == "two_segments_pass"
    env, local = _run_segment(tmp_path, fd.DEFAULT_LOCATION, reverify=reverify)
    infra = {"b_functest_rc": 1} if scenario == "segment_run_infra" else {}
    _iso_env, isolated = _run_segment(tmp_path, "EL-2", reverify=reverify, **infra)

    local_doc = _report(local)
    assert (local_doc["verdict"], local_doc["reason_code"]) == PENDING, local_doc["notes"]
    assert local_doc["execution_location"] is None and local_doc["exit_item_id"] == fd.LINUX_L15
    assert all(row["diff"]["not_in_segment"]["b"] == [EL2_CASE] for row in local_doc["rounds"])
    assert {side["git_revision"] for side in local_doc["sides"] if side["label"] == "B"} \
        == {json.loads((env.side("B").bundle_dir / "release-manifest.json").read_text())["git_revision"]}

    if scenario == "two_segments_pass":
        iso_doc = _report(isolated)
        assert (iso_doc["verdict"], iso_doc["reason_code"]) == PENDING, iso_doc["notes"]
        assert iso_doc["execution_location"] == "EL-2"
        assert len(local_doc["rounds"]) == len(iso_doc["rounds"]) == 2
        out_path = tmp_path / "exit" / "exit-report.json"
        result = _assemble(env, [local, isolated], out_path)
        assert (result["verdict"], result["reason_code"]) == ("PASS", None), result["notes"]
        assert _assembly_notes(result) == []
        assert json.loads(out_path.read_text(encoding="utf-8")) == result
        rows = {row["case_id"]: row for row in result["rows"]}
        assert rows[EL2_CASE]["executed_at"] == {"a": "EL-2", "b": "EL-2"}
        assert all(row["resolved"] is True for row in rows.values()), rows
        assert all(row["executed_at"] == {"a": "EL-1", "b": "EL-1"}
                   for case_id, row in rows.items() if case_id != EL2_CASE)
        assert _assemble(env, [isolated, local])["verdict"] == "PASS"
        return

    if scenario == "missing_segment":
        for reports in ([local], [isolated]):
            result = _assemble(env, reports)
            assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
            assert any(note.startswith("segment assembly: missing (row, side): ") for note in _assembly_notes(result))
        result = _assemble(env, [local])
        assert {f"segment assembly: missing (row, side): {side} {EL2_CASE}" for side in ("a", "b")} \
            <= set(_assembly_notes(result))
        return

    if scenario == "candidate_mismatch":
        for key, value, label in (
            ("git_revision", fd.OTHER_REVISION, "b_git_revision"),
            ("release_manifest_sha256", "c" * 64, "b_release_manifest_sha256"),
        ):
            other = _tampered(isolated, tmp_path / f"other-{key}.json", key, value)
            result = _assemble(env, [local, other])
            assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
            assert f"segment assembly: segments disagree on {label}" in _assembly_notes(result), result["notes"]
        return

    iso_doc = _report(isolated)
    assert iso_doc["verdict"] == "INFRA_ERROR" and iso_doc["reason_code"] != PENDING[1], iso_doc["notes"]
    result = _assemble(env, [local, isolated])
    assert (result["verdict"], result["reason_code"]) == (iso_doc["verdict"], iso_doc["reason_code"]), result["notes"]
