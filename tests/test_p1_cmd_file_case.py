"""p1-cmd-file：板端工具探測與判定；傳輸本身以替身模擬。"""
from __future__ import annotations

import os
import shutil
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

from realhw.cases import p1_cmd
from sw_core.file_transfer import _chunk_command


class _Cli:
    def __init__(self, stdout="TOOLS_OK_42\nTOOLS_CHECKED_42", status="done", corrupt=False,
                 status_ok=True, pull_ok=True):
        self.status_ok, self.pull_ok = status_ok, pull_ok
        self.stdout, self.status, self.corrupt, self.data, self.argv = stdout, status, corrupt, b"", []

    def submit_and_wait(self, _com, _cmd, **_kw):
        return {"status": self.status, "stdout": self.stdout}

    def run(self, *argv, **_kw):
        self.argv.append(argv)
        if "push" in argv:
            time.sleep(0.05)  # 讓狀態查詢執行緒至少跑一次
            self.data = Path(argv[argv.index("--local") + 1]).read_bytes()
        elif "pull" in argv:
            Path(argv[argv.index("--local") + 1]).write_bytes(b"x" if self.corrupt else self.data)
            return {"ok": self.pull_ok}
        elif "status" in argv and self.status_ok is None:
            raise TimeoutError("status")
        return {"ok": self.status_ok if "status" in argv else True}


def _run(tmp_path, cli):
    result = p1_cmd.p1_cmd_file(SimpleNamespace(sw=cli, case_dir=tmp_path / "case", note=lambda *_a: None))
    return result.verdict, result.reason_code or ""


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(("cli", "expected"), [
    (_Cli(), ("PASS", "")),
    (_Cli("TOOLS_CHECKED_42"), ("SKIP", "target_tool_missing")),
    (_Cli("", status="timeout"), ("FAIL", "tools_probe_failed")),
    (_Cli(corrupt=True), ("FAIL", "file_md5_mismatch")),
    (_Cli(pull_ok=False), ("FAIL", "file_pull_failed")),
    (_Cli(status_ok=False), ("FAIL", "rpc_unanswered")),
    (_Cli(status_ok=None), ("FAIL", "rpc_unanswered")),
], ids=["pass", "no_tools", "probe_failed", "corrupt", "pull_failed", "rpc_refused", "rpc_timeout"])
def test_verdict(tmp_path, cli, expected):
    assert _run(tmp_path, cli) == expected


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_encoded_file_fits_the_python_rx_window():
    assert p1_cmd._FILE_BYTES * 4 / 3 * 66 / 64 < 131072 * 0.9


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_push_lines_fit_the_prpl_console(tmp_path):
    cli = _Cli()
    assert _run(tmp_path, cli) == ("PASS", "")
    push = next(argv for argv in cli.argv if "push" in argv)
    chunk = int(push[push.index("--chunk-size") + 1])
    encoded = "A" * (-(-chunk // 3) * 4)
    assert max(len(_chunk_command(encoded, "openssl", op, "/tmp/rhw.bin." + "x" * 40)) for op in (">", ">>")) < 480


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(("tools", "usable"), [
    (("base64", "md5sum"), True), (("openssl", "md5sum"), True), (("md5sum",), False), (("base64",), False),
], ids=["base64", "openssl_only", "no_codec", "no_md5sum"])
def test_probe_runs_in_a_real_shell(tmp_path, tools, usable):
    for name in ("which", *tools):
        found = shutil.which(name)
        if found is None:
            pytest.skip(f"主機沒有 {name}")
        os.symlink(found, tmp_path / name)
    out = subprocess.run(["/bin/sh", "-c", p1_cmd._TOOLS_PROBE], env={"PATH": str(tmp_path)},
                         capture_output=True, text=True, timeout=10).stdout
    assert ("TOOLS_OK_42" in out, "TOOLS_CHECKED_42" in out) == (usable, True)
