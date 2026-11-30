"""T5 POSIX state.json 特殊檔案反例；子程序只用來界定 FIFO 探測時間。"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]


@pytest.mark.parametrize(
    "kind, expected",
    [
        ("fifo", "state unreadable"),
        ("fifo-symlink", "state unreadable"),
        ("dangling-symlink", "state unreadable"),
        ("json-symlink", "state polluted"),
    ],
    ids=["fifo", "symlink-to-fifo", "dangling-symlink", "regular-json-symlink"],
)
def test_hardware_state_special_file_probe_is_bounded(tmp_path, kind, expected):
    state_dir = tmp_path / "state-dir"
    state_dir.mkdir()
    state_file = state_dir / "state.json"
    if kind == "fifo":
        os.mkfifo(state_file)
    elif kind == "fifo-symlink":
        fifo = tmp_path / "no-writer.fifo"
        os.mkfifo(fifo)
        os.symlink(str(fifo), state_file)
    elif kind == "dangling-symlink":
        os.symlink(str(tmp_path / "missing.json"), state_file)
    else:
        target = tmp_path / "ordinary.json"
        target.write_text('{"bindings":{"COM0":"/tmp/contaminated"}}', encoding="utf-8")
        os.symlink(str(target), state_file)

    probe = (
        "import json, sys\n"
        "from tools.stage3.dut_state import _state_violation\n"
        "print(json.dumps(_state_violation({'SERIALWRAP_STATE_DIR': sys.argv[1]}, None)))\n"
    )
    result = subprocess.run(
        [sys.executable, "-c", probe, str(state_dir)],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == expected
