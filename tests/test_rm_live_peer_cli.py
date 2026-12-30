"""rm-live 對端容器：有受測安裝包就掛入並用它的 CLI，否則命令序列照舊。"""
from __future__ import annotations

import subprocess
from types import SimpleNamespace

import pytest

from realhw.cases import remote

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


@pytest.fixture
def calls(monkeypatch):
    seen: list[list[str]] = []

    def run(argv, **_kw):
        seen.append(list(argv))
        return subprocess.CompletedProcess(argv, 1, "{}", "")

    monkeypatch.setattr(remote.subprocess, "run", run)
    for name in ("SERIALWRAP_CLI_BUNDLE_DIR", "SW_STAGE3_RESOURCE_TAG", "DOCKERFILE"):
        monkeypatch.delenv(name, raising=False)
    return seen


def _argv(calls, tmp_path):
    ctx = SimpleNamespace(case_dir=tmp_path, note=lambda *_a: None)
    remote._start_ssh_peer(ctx, "e2e")
    remote._agent_exec("peer", "session", "list")
    remote._ensure_image(ctx)
    return (next(a for a in calls if a[1] == "run"), next(a for a in calls if a[1] == "exec"),
            next(a for a in calls if a[1] == "build"))


def test_without_bundle_uses_the_image_cli(calls, tmp_path):
    run, execute, build = _argv(calls, tmp_path)
    assert "--mount" not in run and execute[5] == "serialwrap" and "-f" not in build


def test_with_bundle_mounts_it_read_only_and_uses_its_cli(calls, tmp_path, monkeypatch):
    monkeypatch.setenv("SERIALWRAP_CLI_BUNDLE_DIR", str(tmp_path))
    monkeypatch.setenv("DOCKERFILE", "x.Dockerfile")
    run, execute, build = _argv(calls, tmp_path)
    mount = run[run.index("--mount") + 1]
    assert mount == f"type=bind,source={tmp_path.resolve()},target=/opt/sw-bundle,readonly"
    assert run.index("--mount") < run.index(remote._IMAGE_TAG)
    assert execute[5] == "/opt/sw-bundle/bin/serialwrap" and build[build.index("-f") + 1] == "x.Dockerfile"
