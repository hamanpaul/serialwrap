"""T6-2 L2／L3 接線 PR E 審查修正的回歸測試：報告目錄與帳密檔清點的「權限錯誤」（RS-4）。

規則（先於實作）：RES-1——報告目錄的 lstat／stat 權限錯誤、目錄內某一項分不出是不是目錄（``DirEntry.is_dir`` 拋
``OSError``）＝查不清楚，不得當成沒有帳密檔；只有確認是連結／一般檔或確認已消失才略過。

- ``test_unreadable_report_root_is_not_clean``：真的拿掉報告根目錄的搜尋權限（非 root 時子項查不到；root 看得到，
  則列為殘留，兩者都不是乾淨）。
- ``test_report_dir_stat_failure_is_unknown``：攔在 ``os.lstat``／``os.stat``，固定「對該報告目錄查詢失敗」，不受執行身分影響。
- ``test_unclassifiable_entry_inside_report_dir_is_unknown``：攔在 ``os.scandir`` 的 ``DirEntry.is_dir``。
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any

import pytest

TAG = "0123456789abcdef"


def _same(path: Any, target: str) -> bool:
    try:
        return os.fspath(path) == target
    except TypeError:                  # 描述子（整數）等：不是路徑
        return False


def _survey_reports(tmp_path: Path, reports: Path) -> Any:
    from stage3_fakes import FakeClock
    from tools.stage3 import side_resources

    proc_root = tmp_path / "proc"
    proc_root.mkdir(exist_ok=True)
    clock = FakeClock()
    return side_resources.survey(TAG, not_before=0, proc_root=proc_root, clock=clock.now, sleep=clock.sleep,
                                 report_roots=[reports])


def _plant_creds(tmp_path: Path) -> tuple[Path, Path]:
    reports = tmp_path / "reports"
    own = reports / f"tp-20261223-{TAG}"
    (own / "f10-case").mkdir(parents=True)
    creds = own / "f10-case" / "creds.env"
    creds.write_text("secret-not-read", encoding="utf-8")
    return reports, creds


def _assert_not_clean(survey: Any) -> None:
    problems = list(survey.problems)
    assert problems, "查不清楚不得當成乾淨：problems 是空的"
    assert all("(credentials" in problem for problem in problems), problems
    if not survey.credentials:
        assert problems == ["side resource scan unavailable (credentials)"], problems


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_unreadable_report_root_is_not_clean(tmp_path):
    """報告根目錄可列名稱、卻沒有搜尋權限（只有 r）：子項查不到，要記成查不清楚。（root 看得到時則列為殘留。）"""
    reports, _creds = _plant_creds(tmp_path)
    reports.chmod(0o400)
    try:
        survey = _survey_reports(tmp_path, reports)
    finally:
        reports.chmod(0o700)
    _assert_not_clean(survey)


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_report_dir_stat_failure_is_unknown(monkeypatch, tmp_path):
    """對該報告目錄的 lstat／stat 失敗（權限、I/O 錯誤）：不是「已確認不是目錄」，要記成查不清楚。"""
    reports, _creds = _plant_creds(tmp_path)
    target = str(reports / f"tp-20261223-{TAG}")
    real_lstat, real_stat = os.lstat, os.stat

    def lstat(path: Any, *args: Any, **kwargs: Any) -> Any:
        if _same(path, target):
            raise PermissionError(13, "Permission denied")
        return real_lstat(path, *args, **kwargs)

    def stat(path: Any, *args: Any, **kwargs: Any) -> Any:
        if _same(path, target):
            raise PermissionError(13, "Permission denied")
        return real_stat(path, *args, **kwargs)

    monkeypatch.setattr(os, "lstat", lstat)
    monkeypatch.setattr(os, "stat", stat)
    survey = _survey_reports(tmp_path, reports)
    assert list(survey.credentials) == [] and list(survey.report_dirs) == []
    assert list(survey.problems) == ["side resource scan unavailable (credentials)"]


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_unclassifiable_entry_inside_report_dir_is_unknown(monkeypatch, tmp_path):
    """目錄內某一項分不出是不是目錄（``DirEntry.is_dir`` 拋 ``OSError``，例如 d_type 未知又 stat 失敗）：
    不得悄悄當成檔案略過，要記成查不清楚。"""
    reports, _creds = _plant_creds(tmp_path)
    inner = str(reports / f"tp-20261223-{TAG}" / "f10-case")
    real_scandir = os.scandir

    class Entry:
        def __init__(self, entry: Any) -> None:
            self._entry = entry
            self.name = entry.name
            self.path = entry.path

        def is_dir(self, *args: Any, **kwargs: Any) -> bool:
            raise PermissionError(13, "Permission denied")

        def is_symlink(self) -> bool:
            return False

    class Scan:
        def __init__(self, path: Any) -> None:
            self._scan = real_scandir(path)
            self._wrap = _same(path, os.path.dirname(inner))

        def __enter__(self) -> "Scan":
            return self

        def __exit__(self, *exc: object) -> None:
            self._scan.close()

        def __iter__(self) -> "Scan":
            return self

        def __next__(self) -> Any:
            entry = next(self._scan)
            return Entry(entry) if self._wrap else entry

        def close(self) -> None:
            self._scan.close()

    monkeypatch.setattr(os, "scandir", Scan)
    survey = _survey_reports(tmp_path, reports)
    problems = list(survey.problems)
    assert problems and all("(credentials" in problem for problem in problems), problems
