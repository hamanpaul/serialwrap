from __future__ import annotations

import json
import os
import secrets
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

from tools.stage3.proc import run_cmd

# 平台 marker 放在各函式：本檔含 posix_only 的節點（T6-2 L2／L3 接線 PR E 的 E-6、E-7），稽核禁止模組層與函式層混用。
pytestmark = [pytest.mark.process_rpc]

ROOT = Path(__file__).resolve().parents[1]


@pytest.mark.core_portable
def test_run_cmd_timeout():
    result = run_cmd([sys.executable, "-c", "import time;time.sleep(5)"], timeout=0.2)
    assert result.rc == -1 and result.timed_out


@pytest.mark.core_portable
def test_run_cmd_forwards_env_and_cwd(tmp_path):
    code = "import os,sys;sys.stdout.write(os.environ['S3_T1_PROBE'] + '|' + os.getcwd())"
    env = {**os.environ, "S3_T1_PROBE": "probe-42"}
    result = run_cmd([sys.executable, "-c", code], env=env, cwd=tmp_path, timeout=30)
    assert result.rc == 0 and not result.timed_out
    value, cwd = result.stdout.split("|", 1)
    assert value == "probe-42"
    assert Path(cwd).resolve() == tmp_path.resolve()


@pytest.mark.core_portable
def test_run_cmd_bytes_output_preserves_nul_and_control_bytes():
    payload = b"reports/name\r\npart.json\0reports/next\nname.json\0"
    code = "import sys;sys.stdout.buffer.write(" + repr(payload) + ")"
    result = run_cmd([sys.executable, "-c", code], bytes_output=True, timeout=30)

    assert result.rc == 0 and not result.timed_out
    assert result.stdout == payload


@pytest.mark.core_portable
def test_spawn_writes_output_to_pid_named_log(tmp_path):
    from tools.stage3 import proc

    handle = proc.spawn([sys.executable, "-c", "import sys;sys.stdout.write('hello')"], cwd=tmp_path)
    assert handle.wait(timeout=20) == 0
    assert (tmp_path / f"spawn-{handle.pid}.log").read_bytes() == b"hello"
    assert handle.log_error is None


@pytest.mark.core_portable
def test_spawn_keeps_draining_after_log_write_failure(tmp_path):
    from tools.stage3 import proc

    code = "import sys,time;time.sleep(0.5);sys.stdout.buffer.write(b'x' * (1 << 20));sys.stdout.flush()"
    handle = proc.spawn([sys.executable, "-c", code], cwd=tmp_path)
    handle._log.close()
    assert handle.wait(timeout=20) == 0
    assert handle.log_error


@pytest.mark.core_portable
def test_public_seed_git_show_matches_manifest_and_attachments():
    from tools.stage3 import required_cases

    evidence_root = ROOT / "docs" / "rust-refactor" / "evidence"
    manifest = json.loads((evidence_root / "denominators" / "source-manifest.json").read_text(encoding="utf-8"))

    def git_show(revision: str, repo_path: str) -> bytes:
        result = subprocess.run(
            ["git", "show", f"{revision}:{repo_path}"], cwd=ROOT, capture_output=True, check=False
        )
        assert result.returncode == 0, result.stderr.decode("utf-8", errors="replace")
        return result.stdout

    assert required_cases.verify_seed_sources(manifest, evidence_root=evidence_root, source_reader=git_show) == []


def _init_repo(tmp_path: Path) -> Path:
    repo = tmp_path / "repo"
    repo.mkdir()
    git = ["git", "-c", "user.name=stage3-test", "-c", "user.email=stage3-test@example.invalid",
           "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"]
    subprocess.run(git + ["init", "-q"], cwd=repo, check=True)
    (repo / "present.txt").write_bytes(b"a\nb\n")
    subprocess.run(git + ["add", "present.txt"], cwd=repo, check=True)
    subprocess.run(git + ["commit", "-q", "-m", "init"], cwd=repo, check=True)
    return repo


@pytest.mark.core_portable
def test_git_show_missing_path_is_locale_independent(tmp_path, monkeypatch):
    # 「路徑不在 revision」的判定不得依賴 git 英文訊息；非英文 locale（例如 zh_TW）下首個 PR 的 base 無鎖仍須回 None
    from tools.stage3.required_cases import _git_show

    repo = _init_repo(tmp_path)
    for key, value in (("LANGUAGE", "zh_TW"), ("LC_ALL", "zh_TW.UTF-8"), ("LANG", "zh_TW.UTF-8")):
        monkeypatch.setenv(key, value)
    assert _git_show(repo, "HEAD", "present.txt") == b"a\nb\n"
    assert _git_show(repo, "HEAD", "tests/acceptance/missing.json") is None
    (repo / "untracked.json").write_text("{}", encoding="utf-8")       # 磁碟上有、revision 沒有
    assert _git_show(repo, "HEAD", "untracked.json") is None


@pytest.mark.core_portable
def test_git_show_unknown_revision_raises(tmp_path):
    from tools.stage3.required_cases import _git_show

    repo = _init_repo(tmp_path)
    with pytest.raises(ValueError):
        _git_show(repo, "0" * 40, "present.txt")
    with pytest.raises(ValueError):
        _git_show(repo, "no-such-ref", "present.txt")


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR E：引擎收尾寬限（EN-6）
#
# 情況表 E-6、E-7。``run_cmd`` 新增 ``stop_grace_s``（預設 0，行為不變）與 ``pass_fds``：
# - ``stop_grace_s > 0`` 時，子行程自成 session；逾時或被中斷時對它送**一次** SIGINT，等到它結束或寬限到期，到期才殺
#   整個行程群組；逾時仍回 ``timed_out=True``，被中斷則在收尾後重拋（中斷不得被吞掉：上層靠它走中止路徑）。
# - 只管得到引擎自己的行程群組：自成 session 的孫行程殺不到，由殘留清點（RS-3）列出。
# 同步一律靠檔案與子行程自己的事件；逾時觸發的 TIMEOUT_S 只需大於子行程啟動時間，不作為時序斷言。

ENGINE_CODE = r"""
import os, signal, subprocess, sys, time
work, mode = sys.argv[1], sys.argv[2]
def put(name, text):
    with open(os.path.join(work, name), "a", encoding="utf-8") as handle:
        handle.write(text)
def on_sigint(signum, frame):
    put("sigint.log", "%.6f\n" % time.monotonic())
    if mode == "cleans_up":
        put("cleaned", "1")
        os._exit(0)
signal.signal(signal.SIGINT, on_sigint)
put("pid.txt", "%d\n" % os.getpid())
put("session.txt", "%s %s\n" % (os.getsid(0) == os.getpid(), os.getpgid(0) == os.getpid()))
if mode == "detached":
    sleeper = [sys.executable, "-c", "import time; time.sleep(120)"]
    sibling = subprocess.Popen(sleeper)                                         # 同一個行程群組
    quiet = dict(stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    detached = subprocess.Popen(sleeper, start_new_session=True, **quiet)       # 自成 session（拋棄式 daemon）
    put("grandchildren.txt", "%d %d\n" % (sibling.pid, detached.pid))
put("ready", "1")
parent = os.environ.get("E6_KILL_PARENT")
if parent and os.getppid() == int(parent):
    os.kill(int(parent), signal.SIGINT)
while True:
    time.sleep(1)
"""

TIMEOUT_S = 3.0
RESOURCE_TAG_ENV = "SW_STAGE3_RESOURCE_TAG"


def _alive(pid: int) -> bool:
    try:
        raw = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except (FileNotFoundError, ProcessLookupError):
        return False
    return raw[raw.rfind(")") + 2:].split()[0] not in ("Z", "X")


def _wait_dead(pid: int, budget_s: float = 15.0) -> bool:
    """輪詢到行程消失或變成殭屍（有界輪詢，不是固定睡眠）。"""
    deadline = time.monotonic() + budget_s
    while time.monotonic() < deadline:
        if not _alive(pid):
            return True
        time.sleep(0.02)
    return not _alive(pid)


def _kill_tagged(pids: list[int], tag: str) -> list[int]:
    """測試收尾：只對環境帶本次標記的行程送 SIGKILL（標記是隨機值，避免誤殺被重複使用的 pid）。回傳實際送出 SIGKILL 的 pid。"""
    want = f"{RESOURCE_TAG_ENV}={tag}".encode()
    killed: list[int] = []
    for pid in pids:
        try:
            environ = Path(f"/proc/{pid}/environ").read_bytes().split(b"\0")
        except OSError:
            continue
        if want in environ:
            try:
                os.kill(pid, signal.SIGKILL)
                killed.append(pid)
            except OSError:
                pass
    return killed


def _reap_tagged(pids: list[int], tag: str, budget_s: float = 15.0) -> None:
    """殺掉標記相符的存活子行程並 waitpid 回收（只回收自己剛殺的：標記相符才送 SIGKILL，不碰其他 pid）。"""
    deadline = time.monotonic() + budget_s
    for pid in _kill_tagged(pids, tag):
        while time.monotonic() < deadline:
            try:
                done, _ = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                break
            if done == pid:
                break
            time.sleep(0.01)


def _ints(path: Path) -> list[int]:
    return [int(token) for token in path.read_text(encoding="utf-8").split()] if path.is_file() else []


@pytest.mark.posix_only
@pytest.mark.parametrize("mode", ["child_cleans_up", "ignores_sigint", "detached_grandchild"])
def test_stop_grace(tmp_path, mode):
    from tools.stage3 import release_check
    from tools.stage3.proc import run_cmd

    engine_mode = {"child_cleans_up": "cleans_up", "ignores_sigint": "ignores", "detached_grandchild": "detached"}[mode]
    grace = 20.0 if mode == "child_cleans_up" else 1.0
    previous = signal.getsignal(signal.SIGINT)
    for trigger in ("timeout", "interrupt"):
        work = tmp_path / trigger
        work.mkdir()
        tag = secrets.token_hex(8)
        env = {**os.environ, RESOURCE_TAG_ENV: tag}
        if trigger == "interrupt":
            env["E6_KILL_PARENT"] = str(os.getpid())
        argv = [sys.executable, "-c", ENGINE_CODE, str(work), engine_mode]
        boot_before = release_check.boot_ticks_now()
        result = None
        interrupted = False
        signal.signal(signal.SIGINT, signal.default_int_handler)
        try:
            try:
                if trigger == "timeout":
                    result = run_cmd(argv, env=env, timeout=TIMEOUT_S, stop_grace_s=grace)
                else:
                    result = run_cmd(argv, env=env, timeout=120, stop_grace_s=grace)
            except KeyboardInterrupt:
                interrupted = True
            finished = time.monotonic()
            label = f"{mode}/{trigger}"
            assert (work / "ready").is_file(), f"{label}：子行程在觸發前還沒就緒"
            if trigger == "timeout":
                assert result is not None and result.timed_out and result.rc == -1, label
            else:
                assert interrupted, f"{label}：被中斷後必須重拋 KeyboardInterrupt（run_cmd 不得吞掉）"
            # 只收到 1 次 SIGINT；引擎自成 session 與行程群組。
            stamps = [float(line) for line in (work / "sigint.log").read_text(encoding="utf-8").split()] \
                if (work / "sigint.log").is_file() else []
            assert len(stamps) == 1, f"{label}：SIGINT 次數 {len(stamps)}"
            assert (work / "session.txt").read_text(encoding="utf-8").split() == ["True", "True"], label
            engine_pid = _ints(work / "pid.txt")[0]
            assert _wait_dead(engine_pid), f"{label}：引擎沒有結束"
            elapsed_after_sigint = finished - stamps[0]
            if mode == "child_cleans_up":
                assert (work / "cleaned").is_file(), label
                assert elapsed_after_sigint < grace / 2, f"{label}：引擎已自行收尾，不該等滿寬限（{elapsed_after_sigint:.1f}s）"
            else:
                assert not (work / "cleaned").exists(), label
                # 不理會 SIGINT：等到寬限到期才殺整個行程群組。
                assert elapsed_after_sigint >= grace * 0.8, f"{label}：寬限沒等完（{elapsed_after_sigint:.2f}s）"
                assert elapsed_after_sigint < grace + 30, label
            if mode == "detached_grandchild":
                sibling_pid, detached_pid = _ints(work / "grandchildren.txt")
                assert _wait_dead(sibling_pid), f"{label}：同行程群組的孫行程應被一起殺掉"
                assert _alive(detached_pid), f"{label}：自成 session 的孫行程應還活著"
                # 殺不到的孫行程要被殘留清點列出（RS-3：以隨機標記找，不用名稱）。
                from stage3_fakes import FakeClock
                from tools.stage3 import side_resources

                clock = FakeClock()
                survey = side_resources.survey(tag, not_before=boot_before, clock=clock.now, sleep=clock.sleep)
                assert {item["pid"] for item in survey.processes} == {detached_pid}, label
                assert any("left behind" in problem for problem in survey.problems), label
        finally:
            signal.signal(signal.SIGINT, previous)
            _kill_tagged(_ints(work / "pid.txt") + _ints(work / "grandchildren.txt"), tag)


@pytest.mark.posix_only
def test_run_cmd_default_unchanged(tmp_path):
    from tools.stage3.proc import CmdResult, run_cmd

    # 不帶新參數：結果內容、行程群組與描述子行為都與現在相同。
    marker = tmp_path / "inherit-probe"
    marker.write_text("x", encoding="utf-8")
    leaked = os.open(marker, os.O_RDONLY)
    os.set_inheritable(leaked, True)          # 模擬呼叫端意外留下可繼承的描述子
    probe = (
        "import json,os,sys;"
        "targets=[];"
        "[targets.append(os.readlink('/proc/self/fd/'+n)) for n in os.listdir('/proc/self/fd') if os.path.islink('/proc/self/fd/'+n)];"
        "sys.stderr.write('err');"
        "sys.stdout.write(json.dumps({'sid':os.getsid(0),'pgid':os.getpgid(0),'fds':targets}));"
        "sys.exit(3)"
    )
    try:
        result = run_cmd([sys.executable, "-c", probe], timeout=60)
    finally:
        os.close(leaked)
    assert isinstance(result, CmdResult)
    assert (result.rc, result.stderr, result.timed_out) == (3, "err", False)
    info = json.loads(result.stdout)
    assert (info["sid"], info["pgid"]) == (os.getsid(0), os.getpgid(0)), "預設不得自成 session 或行程群組"
    assert os.path.realpath(marker) not in info["fds"], "描述子不得外流到子行程"

    # 被中斷：與現在一樣殺掉子行程並重拋，不對它送 SIGINT、不另設寬限。
    _check_default_interrupt(tmp_path / "interrupt", run_cmd, tag=secrets.token_hex(8))


INTERRUPT_CODE = (
    "import os,signal,sys,time\n"
    "work,parent=sys.argv[1],int(sys.argv[2])\n"
    "def on_int(*_):\n"
    "    open(os.path.join(work,'sigint.log'),'a').write('1')\n"
    "signal.signal(signal.SIGINT,on_int)\n"
    "open(os.path.join(work,'pid.txt'),'w').write(str(os.getpid()))\n"
    "if os.getppid()==parent: os.kill(parent,signal.SIGINT)\n"
    "while True: time.sleep(1)\n"
)


def _check_default_interrupt(work: Path, run, *, tag: str, dead_budget_s: float = 15.0) -> None:
    """E-7 的「被中斷」段：預設行為殺掉子行程並重拋，不對它送 SIGINT。

    ``run`` 是受測的 ``run_cmd``（單元測試可換成模擬回歸的替身）。子行程帶隨機標記；本函式自己負責收尾，
    不得依賴受測的 ``run`` 清理子行程（它回歸時，子行程會是個永久存活的無限迴圈）。
    """
    work.mkdir()
    env = {**os.environ, RESOURCE_TAG_ENV: tag}
    previous = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGINT, signal.default_int_handler)
    try:
        interrupted = False
        try:
            run([sys.executable, "-c", INTERRUPT_CODE, str(work), str(os.getpid())], env=env, timeout=120)
        except KeyboardInterrupt:
            interrupted = True
        assert interrupted
        pid = _ints(work / "pid.txt")[0]
        assert _wait_dead(pid, dead_budget_s), "預設行為：KeyboardInterrupt 傳出後子行程已被殺掉（標準庫不會在中斷時回收，殭屍不算活著）"
        assert not (work / "sigint.log").exists(), "預設不得對子行程送 SIGINT"
    finally:
        signal.signal(signal.SIGINT, previous)
        _reap_tagged(_ints(work / "pid.txt"), tag)


@pytest.mark.posix_only
def test_default_interrupt_probe_leaves_no_child_when_run_cmd_regresses(tmp_path):
    # 審查 STAGE3-99b39e3-1：受測的 run_cmd 回歸成「被中斷卻不殺子行程」時，E-7 要紅，但不得留下永久存活的子行程。
    tag = secrets.token_hex(8)
    work = tmp_path / "interrupt"

    def regressed_run_cmd(argv, *, env=None, timeout=None):
        process = subprocess.Popen(argv, env=env)
        process.wait()                       # 被中斷時 KeyboardInterrupt 直接往上傳，子行程沒人管

    try:
        with pytest.raises(AssertionError):
            _check_default_interrupt(work, regressed_run_cmd, tag=tag, dead_budget_s=1.0)
        alive = [pid for pid in _ints(work / "pid.txt") if _alive(pid)]
        assert alive == [], f"E-7 失敗後仍有存活的子行程：{alive}"
    finally:
        _reap_tagged(_ints(work / "pid.txt"), tag)   # 這個回歸測試自己不得留下行程（即使它轉紅）
