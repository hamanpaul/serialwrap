"""win-runner.sh／win-stage-lib.sh 的 WSL interop 唯讀探測有界重試（0.5.1 rc.2 gate 基礎設施修正）。

以 PATH 上的假 cmd.exe／wslpath／powershell.exe 驅動；不啟動任何 Windows 程式，也不需要 WSL interop。
斷言：暫時性失敗會重試（最多 4 次）；全失敗時保留最後一次 stderr 與 rc、原失敗訊息與結束碼不變（fail-closed）；
測試執行檔的啟動不在重試範圍。
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
RUNNER = ROOT / "scripts/rust/win-runner.sh"
LIB = ROOT / "scripts/rust/win-stage-lib.sh"

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]
needs_bash = pytest.mark.skipif(shutil.which("bash") is None, reason="需要 bash")

# 假 cmd.exe：以計數檔記錄每種探測的呼叫次數；FAIL_<kind>=N 表示前 N 次失敗（rc=1＋stderr），之後成功。
FAKE_CMD = r"""#!/usr/bin/env bash
kind=other
[[ "$*" == "/c exit 0" ]] && kind=preflight
[[ "$*" == *LOCALAPPDATA* ]] && kind=lad
counter="$FAKE_DIR/count.$kind"
n=$(( $(cat "$counter" 2>/dev/null || echo 0) + 1 ))
echo "$n" >"$counter"
fail_var="FAIL_$kind"
if (( n <= ${!fail_var:-0} )); then
  echo "fake interop failure #$n ($kind)" >&2
  exit 1
fi
if [[ "$kind" == lad ]]; then
  printf 'C:\\Users\\fake\\AppData\\Local\r\n'
fi
exit 0
"""


def _fake_path(tmp_path: Path) -> dict[str, str]:
    bindir = tmp_path / "bin"
    bindir.mkdir()
    for name, body in {
        "cmd.exe": FAKE_CMD,
        "powershell.exe": "#!/usr/bin/env bash\nexit 0\n",
        "wslpath": '#!/usr/bin/env bash\necho "$FAKE_DIR/lad"\n',
    }.items():
        path = bindir / name
        path.write_text(body, encoding="utf-8")
        path.chmod(0o755)
    (tmp_path / "lad").mkdir()
    clean = [p for p in os.environ["PATH"].split(":") if not p.startswith("/mnt/")]
    env = dict(os.environ)
    env["PATH"] = ":".join([str(bindir), *clean])
    env["FAKE_DIR"] = str(tmp_path)
    env["SW_WIN_PROBE_DELAYS"] = "0 0 0"
    return env


def _count(tmp_path: Path, kind: str) -> int:
    path = tmp_path / f"count.{kind}"
    return int(path.read_text()) if path.exists() else 0


def _runner(tmp_path: Path, exe: Path, **extra: str) -> subprocess.CompletedProcess[str]:
    env = _fake_path(tmp_path)
    env.update(extra)
    return subprocess.run(
        [str(RUNNER), str(exe)], text=True, capture_output=True, env=env, check=False, timeout=60
    )


@needs_bash
def test_runner_preflight_retries_transient_failures_then_proceeds(tmp_path: Path) -> None:
    out = _runner(tmp_path, tmp_path / "missing.exe", FAIL_preflight="2")
    assert _count(tmp_path, "preflight") == 3
    # 通過 preflight 後才會走到「執行檔不存在」；其餘探測沒有被觸發
    assert "Windows executable 不存在" in out.stderr, out.stderr
    assert out.returncode == 2


@needs_bash
def test_runner_preflight_fails_closed_after_four_attempts_keeping_last_stderr(tmp_path: Path) -> None:
    out = _runner(tmp_path, tmp_path / "missing.exe", FAIL_preflight="99")
    assert _count(tmp_path, "preflight") == 4
    assert out.returncode == 2
    assert "win-runner.sh: cmd.exe 存在但 WSL interop 無法啟動它；證據不足" in out.stderr
    assert "rc=1" in out.stderr and "fake interop failure #4 (preflight)" in out.stderr, out.stderr
    assert "Windows executable 不存在" not in out.stderr


@needs_bash
def test_runner_localappdata_fails_closed_after_four_attempts_keeping_last_stderr(tmp_path: Path) -> None:
    exe = tmp_path / "t.exe"
    exe.write_bytes(b"x")
    out = _runner(tmp_path, exe, FAIL_lad="99")
    assert _count(tmp_path, "lad") == 4
    assert out.returncode == 2
    assert "win-runner.sh: 無法讀取 Windows LOCALAPPDATA" in out.stderr
    assert "rc=1" in out.stderr and "fake interop failure #4 (lad)" in out.stderr, out.stderr


@needs_bash
def test_runner_localappdata_retries_transient_failure_then_proceeds(tmp_path: Path) -> None:
    exe = tmp_path / "t.exe"
    exe.write_bytes(b"x")
    out = _runner(tmp_path, exe, FAIL_lad="3")
    assert _count(tmp_path, "lad") == 4
    assert "無法讀取 Windows LOCALAPPDATA" not in out.stderr, out.stderr


@needs_bash
@pytest.mark.skipif(not Path("/mnt/c").is_dir(), reason="lib 的探測會 cd /mnt/c")
def test_stage_lib_localappdata_retry_and_fail_closed(tmp_path: Path) -> None:
    env = _fake_path(tmp_path)
    script = f'SW_WIN_TOOL=lib-test; source "{LIB}"; sw_win_require_interop; echo "LAD=$SW_WIN_LAD_UNIX"'
    ok = subprocess.run(["bash", "-c", script], text=True, capture_output=True, env={**env, "FAIL_lad": "3"}, check=False)
    assert ok.returncode == 0, ok.stderr
    assert f"LAD={tmp_path}/lad" in ok.stdout
    assert _count(tmp_path, "lad") == 4
    (tmp_path / "count.lad").unlink()
    bad = subprocess.run(["bash", "-c", script], text=True, capture_output=True, env={**env, "FAIL_lad": "99"}, check=False)
    assert bad.returncode == 2
    assert "lib-test: 無法讀取 Windows LOCALAPPDATA；證據不足" in bad.stderr
    assert "rc=1" in bad.stderr and "fake interop failure #4 (lad)" in bad.stderr
    assert _count(tmp_path, "lad") == 4


@pytest.mark.memory_only
def test_runner_does_not_retry_test_executable_launch() -> None:
    text = RUNNER.read_text(encoding="utf-8")
    assert text.count("probe_retry ") == 3  # 定義＋preflight＋LOCALAPPDATA；其餘呼叫不得套用
    assert "probe_retry" not in text[text.index('cp -- "$exe_source"') :]
