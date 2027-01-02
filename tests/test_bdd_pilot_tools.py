"""只新增試點的產生物與 CI 相依防線（issue 270）。"""
from __future__ import annotations

import importlib
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_committed_features_match_yaml():
    generator = importlib.import_module("tools.bdd_pilot")
    expected = generator.generated_features()
    directory = ROOT / "tests/bdd/features"
    assert {p.name for p in directory.glob("*.feature")} == set(expected)
    for name, content in expected.items():
        assert (directory / name).read_text(encoding="utf-8") == content


@pytest.mark.parametrize("workflow,jobs", [
    ("tests.yml", ("pytest-shard", "pytest", "pytest-re2-shard", "pytest-windows-shard")),
    ("rust.yml", ("rust-linux-cargo", "rust-linux-extra", "rust-linux-blackbox")),
    ("release.yml", ("publish-pytest-shard", "publish-pytest-re2-shard")),
])
def test_collecting_ci_jobs_install_pinned_bdd(workflow, jobs):
    doc = yaml.safe_load((ROOT / ".github/workflows" / workflow).read_text(encoding="utf-8"))
    for name in jobs:
        installs = [s["run"] for s in doc["jobs"][name]["steps"]
                    if "pip install" in s.get("run", "") and "pytest==" in s["run"]]
        assert installs, name
        assert all("pytest-bdd==8.1.0" in command for command in installs), name


def test_test_extra_pins_bdd():
    try:
        import tomllib
    except ModuleNotFoundError:
        import tomli as tomllib

    doc = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    assert "pytest-bdd==8.1.0" in doc["project"]["optional-dependencies"]["test"]
