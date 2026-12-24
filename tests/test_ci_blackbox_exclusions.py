"""`scripts/ci/blackbox_excluded.json`：CI 不執行的黑箱契約測試逐支列出並附理由。

CI 的 rust-linux 匯總以同一份清單核對實際執行；本檔讓「漏列」「多列」在推送前就看得到。黑箱測試只在 POSIX 收集得完整，整檔標 posix_only。
"""
from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.posix_only]

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.ci import exclusions  # noqa: E402

LIST = ROOT / "scripts/ci/blackbox_excluded.json"


def _workflow_selection() -> list[str]:
    """rust.yml 黑箱 harness 的選取參數（-m、--deselect）。"""
    workflow = yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))
    command = next(s["run"] for s in workflow["jobs"]["rust-linux-blackbox"]["steps"] if "scripts.ci.pytest_shard" in str(s.get("run", "")))
    argv = shlex.split(command.split("python3 -m pytest -q ")[1])
    return [token for i, token in enumerate(argv) if token in {"-m", "--deselect"} or (i and argv[i - 1] in {"-m", "--deselect"})]


@pytest.mark.process_rpc
def test_exclusion_list_equals_what_the_workflow_really_excludes(tmp_path):
    """以 workflow 的選取參數實際收集一次：被排除的黑箱測試必須與清單逐支相同。"""
    out = tmp_path / "out"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTEST_", "SW_", "SERIALWRAP_"))}
    run = subprocess.run(
        [sys.executable, "-m", "pytest", "--collect-only", "-q", "tests/contract_blackbox", "--confcutdir=tests/contract_blackbox",
         "-p", "no:cacheprovider", *_workflow_selection(), "-p", "scripts.ci.pytest_shard", "--ci-shard", "1/1",
         "--ci-shard-env", "rust-blackbox", "--ci-shard-out", str(out)],
        cwd=ROOT, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=600,
    )
    assert run.returncode == 0, run.stdout[-3000:] + run.stderr[-3000:]
    excluded = json.loads((out / "shard.json").read_text(encoding="utf-8"))["excluded"]
    listed = exclusions.load(LIST)
    assert sorted(excluded) == sorted(listed), {
        "沒有列入清單": sorted(set(excluded) - set(listed)), "清單多列": sorted(set(listed) - set(excluded))}
