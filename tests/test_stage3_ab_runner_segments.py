"""Stage 3 D-PR1（機制設計 r4 DP-1、DP-7、EL-6）：正式 runner 在凍結處置下的分段接線。

編排者 2026-12-21 裁定第 2 點：處置讀取在 ``round.diff_l15`` 依賴內（``ab_runner`` 以 ``frozen_manifest``、
``frozen_cases`` 交給 ``ab_diff.diff_l15``），需要 runner 層級的測試證明漏傳會轉紅。

以 ``fakes_suites`` 的假 repo（``fixture-small`` 分母）凍結一份小處置檔：全部 FULL，其中一個 bridge 案登記在 EL-2。
同一候選真跑兩次 ``ab_runner.run_ab``（本機段與 EL-2 段，manifest 以 ``execution_location`` 宣告地點，複驗開啟），
只核對 runner 寫出的段報告：

- 單段的 runner verdict 不是出口 verdict：有「不屬本段」的列時，該段判 ``INFRA_ERROR``／``HARNESS_CASE_SET_INCOMPLETE``
  （待組合），不是 PASS，也不是比較器錯誤；
- 本機段每一輪的比較輸出把 EL-2 的 bridge 案列在 ``not_in_segment.b``；段報告的地點、出口與 B 側 ``git_revision`` 正確。

本檔不呼叫任何出口組合入口，也不讀段報告組出口（讀段報告的正式轉接屬 T14B）。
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
import fakes_suites_blackbox as fb
import stage3_fakes as fakes
from tools.stage3 import ab_manifest, ab_runner, release_check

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


def _segment_env(root: Path, location: str) -> tuple[fakes_suites.AbEnv, str]:
    """建一段的假 repo 與 manifest：凍結小處置檔（``EL2_CASE`` 登記在 EL-2），manifest 宣告本段地點、複驗開啟。

    回傳（環境, 凍結處置檔的 SHA256）。
    """
    env = fakes_suites.ab_env(root, denominator="fixture-small",
                              **{"reverify.enabled": True, "reverify.order": ["B", "A"]})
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
    return dataclasses.replace(env, m=m, runner=fakes_suites.SuitesRunner(env.functest, git=git)), fd.sha256(data)


def _run_segment(root: Path, location: str) -> tuple[fakes_suites.AbEnv, str, dict[str, Any]]:
    env, disposition_sha256 = _segment_env(root / location, location)
    clock = fakes.FakeClock()
    out_dir = root / f"out-{location}"
    with env.frozen_checks():
        result = ab_runner.run_ab(
            env.manifest, out_dir=out_dir, repo_root=env.repo, run=env.runner, spawn=env.runner.spawn,
            probe=fakes_suites.RecordingProbe(), clock=clock.now, sleep=clock.sleep, now=clock.iso,
        )
    assert result.report_path == out_dir / "ab-report.json"
    return env, disposition_sha256, json.loads(result.report_path.read_text(encoding="utf-8"))


def test_formal_runner_segments_under_frozen_disposition(tmp_path, monkeypatch):
    """EL-6、DP-1／DP-7：凍結處置下 runner 的本機段與 EL-2 段都判「待組合」，比較輸出依凍結處置只比本段的列。

    漏傳 ``frozen_manifest``（或處置未經 run manifest 讀出）時，比較器不是報錯就是退回沒有處置表的嚴格模式：
    兩段都不會是 ``HARNESS_CASE_SET_INCOMPLETE``，本機段也不會把 EL-2 的案列在 ``not_in_segment``。

    D-PR3（S-I）起 EL-2 段另需與宣告相符的環境佐證；本機段不需要。
    """
    monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV, raising=False)
    env, local_sha, local_doc = _run_segment(tmp_path, fd.DEFAULT_LOCATION)
    evidence = tmp_path / "execution-evidence.json"
    document = fb.write_execution_evidence(evidence, "EL-2")
    monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
    iso_env, iso_sha, iso_doc = _run_segment(tmp_path, "EL-2")
    assert local_sha == iso_sha

    # 兩段：runner verdict 為待組合（不是 PASS，也不是比較器錯誤）；複驗兩輪都有。
    for label, doc in (("EL-1", local_doc), ("EL-2", iso_doc)):
        assert (doc["verdict"], doc["reason_code"]) == PENDING, (label, doc["notes"])
        assert doc["exit_item_id"] == fd.LINUX_L15, label
        assert len(doc["rounds"]) == 2, (label, [row.get("round") for row in doc["rounds"]])

    # 本機段：manifest 未宣告地點（None），每一輪的比較輸出把 EL-2 的 bridge 案列為不屬本段。
    assert local_doc["execution_location"] is None
    for row in local_doc["rounds"]:
        assert row["diff"]["not_in_segment"]["b"] == [EL2_CASE], row["diff"]["not_in_segment"]
        assert row["diff"]["execution_location"] == fd.DEFAULT_LOCATION
        assert row["diff"]["disposition_sha256"] == local_sha
        assert EL2_CASE not in row["diff"]["b_cases"]

    # EL-2 段：manifest 宣告 EL-2；每一輪只比 EL-2 的 bridge 案。
    assert iso_doc["execution_location"] == "EL-2"
    for row in iso_doc["rounds"]:
        assert row["diff"]["execution_location"] == "EL-2"
        assert row["diff"]["disposition_sha256"] == iso_sha
        assert set(row["diff"]["b_cases"]) == {EL2_CASE}, row["diff"]["b_cases"]
        assert EL2_CASE not in row["diff"]["not_in_segment"]["b"]

    # S-I：EL-2 段每一側的報告都記下環境佐證；本機段沒有。
    assert env.runner.functest_calls() and iso_env.runner.functest_calls()
    for side in iso_doc["sides"]:
        recorded = side["suite"]["identity"]["execution_environment"]
        assert {key: recorded[key] for key in ("execution_location", "image_id", "flags_sha256")} == {
            key: document[key] for key in ("execution_location", "image_id", "flags_sha256")}
    assert all("execution_environment" not in side["suite"]["identity"] for side in local_doc["sides"])

    # 段報告的 B 側 git_revision（第 2 輪 fcd31119 的欄位）等於 B bundle release manifest 的 git_revision。
    for label, segment_env, doc in (("EL-1", env, local_doc), ("EL-2", iso_env, iso_doc)):
        b_sides = [side for side in doc["sides"] if side["label"] == "B"]
        assert b_sides and all("git_revision" in side for side in b_sides), label
        expected = json.loads((segment_env.side("B").bundle_dir / "release-manifest.json").read_text())["git_revision"]
        assert {side["git_revision"] for side in b_sides} == {expected}, label


def test_formal_runner_segment_without_environment_evidence_is_infra(tmp_path, monkeypatch):
    """C-2（S-I）：EL-2 段沒有環境佐證時，段報告是 suite INFRA，不是「待組合」；func-test 一次都沒有啟動。"""
    monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV, raising=False)
    env, _, doc = _run_segment(tmp_path, "EL-2")
    assert (doc["verdict"], doc["reason_code"]) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"), doc["notes"]
    assert env.runner.functest_calls() == []
