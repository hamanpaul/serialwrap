"""tests_testpilot 共用隔離 fixture：絕不碰使用者家目錄、production daemon 或真實序列埠。"""
from __future__ import annotations

import os
from pathlib import Path
from typing import Iterator

import pytest


_ISOLATED_ENV_KEYS = (
    "SERIALWRAP_CONFIG_DIR",
    "SERIALWRAP_STATE_DIR",
    "SERIALWRAP_RUN_DIR",
    "SERIALWRAP_LOG_DIR",
    "SERIALWRAP_WAL_DIR",
    "SERIALWRAP_CACHE_DIR",
    "SERIALWRAP_PROFILE_DIR",
    "SERIALWRAP_CONFIG",
    "SERIALWRAP_ENDPOINT",
    "SERIALWRAP_SOCKET",
    "SERIALWRAP_TEST_DEVICE_ALLOWLIST",
    "SERIALWRAP_RELEASE_MANIFEST",
    "SW_STAGE3_TESTBED",
    "SW_STAGE3_RUN_CONTEXT",
    "SW_STAGE3_RESOURCE_TAG",
    "SW_STAGE3_BENCH_LOCK_FD",
    "SW_RELIABILITY_TESTBED",
)


@pytest.fixture(autouse=True)
def _isolate_testpilot_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    """把 HOME、XDG 與所有 SERIALWRAP_* / SW_STAGE3_* 隔離到 tmp_path。"""
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))
    monkeypatch.setenv("XDG_CONFIG_HOME", str(home / ".config"))
    monkeypatch.setenv("XDG_STATE_HOME", str(home / ".local" / "state"))
    monkeypatch.setenv("XDG_DATA_HOME", str(home / ".local" / "share"))
    monkeypatch.setenv("XDG_CACHE_HOME", str(home / ".cache"))
    for key in _ISOLATED_ENV_KEYS:
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("SERIALWRAP_CONFIG_DIR", str(tmp_path / "sw-cfg"))
    monkeypatch.setenv("SERIALWRAP_STATE_DIR", str(tmp_path / "sw-state"))
    monkeypatch.setenv("SERIALWRAP_RUN_DIR", str(tmp_path / "sw-run"))
    monkeypatch.setenv("SERIALWRAP_WAL_DIR", str(tmp_path / "sw-wal"))
    yield
