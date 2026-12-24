"""T6-2 L2／L3 接線 PR E 紅燈測試：本側資源清點 ``tools/stage3/side_resources.py``（情況表 E-9、E-10）。

依據 T6-2 L2／L3 接線設計 RS-1～RS-4、§3.5。設計沒有寫死函式名稱與回傳形狀，本檔釘住下列最小介面（回報 SPEC-GAPS）：

``side_resources.survey(tag, *, not_before, proc_root="/proc", clock=time.monotonic, sleep=time.sleep,
containers=False, run=proc.run_cmd)`` 回傳有兩個屬性的物件：

- ``processes``：本側行程清單，每筆為 dict，鍵 ``pid``、``starttime``（``/proc/<pid>/stat`` 第 22 欄）、``exe``
  （``/proc/<pid>/exe`` 的連結目標）、``name``（``/proc/<pid>/comm``）。與 §6.4 的核對方式（啟動時間與映像都要和清單相同）一致。
- ``problems``：RS-4 的受控字串；有殘留為 ``side resources left behind (<種類>:<數量>)``，查不清楚為
  ``side resource scan unavailable (<種類>)``；乾淨為空。

行為：``not_before`` 是本側開始時間（boot-relative clock ticks，同 ``release_check.boot_ticks_now``）。先輪詢最多 10 秒
等行程自然結束（``clock``、``sleep`` 可注入，測試用假時鐘）；只用 ``/proc/<pid>/environ`` 內的隨機標記辨認，不用名稱。
``containers=True`` 時另以 ``run`` 執行 docker 命令、用標記查名稱。runner 只列清單，不送訊號、不刪除。

唯讀命令 ``python3 -m tools.stage3.side_resources --tag <標記> --instance <實例根>`` 在 stdout 印出一份 JSON 文件，
``processes`` 與上面相同。

新介面一律在測試函式內取用，讓單一測試失敗而不是整個檔案收集失敗。

E-9 用真的子行程（同一支程式、同名，只有環境標記不同）與真的 ``/proc``；E-10 用合成的 ``/proc`` 目錄（沿用
``test_stage3_release_check_posix.py`` 的合成方式），涵蓋「查不清楚不得當成乾淨」與殭屍規則。
"""

from __future__ import annotations

import json
import os
import re
import secrets
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from stage3_fakes import FakeClock
from tools.stage3.proc import CmdResult

REPO_ROOT = Path(__file__).resolve().parents[1]
TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
CHILD_CODE = "import sys; print('ready', flush=True); sys.stdin.read()"
UNAVAILABLE = re.compile(r"^side resource scan unavailable \(\w+\)$")
LEFT_BEHIND = re.compile(r"^side resources left behind \((\w+):(\d+)\)$")


# ---------------------------------------------------------------- E-9 用的真子行程


class _Children:
    """同一支程式（所以名稱相同）、只有環境標記不同的真子行程；結束時一定收乾淨。"""

    def __init__(self) -> None:
        self.items: list[subprocess.Popen] = []

    def spawn(self, tag: str | None) -> subprocess.Popen:
        env = {key: value for key, value in os.environ.items() if key != TAG_ENV}
        if tag is not None:
            env[TAG_ENV] = tag
        child = subprocess.Popen([sys.executable, "-c", CHILD_CODE], env=env, stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, text=True)
        self.items.append(child)
        assert child.stdout is not None and child.stdout.readline().strip() == "ready"
        return child

    def close(self) -> None:
        for child in self.items:
            try:
                if child.stdin is not None and not child.stdin.closed:
                    child.stdin.close()
            except OSError:
                pass
            try:
                child.wait(timeout=30)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=30)
            if child.stdout is not None:
                child.stdout.close()


def _starttime(pid: int) -> int:
    raw = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    return int(raw[raw.rfind(")") + 2:].split()[19])


def _survey(tag: str, *, not_before: int | None, **kwargs: Any) -> tuple[Any, FakeClock, float]:
    from tools.stage3 import side_resources

    clock = kwargs.pop("clock", None) or FakeClock()
    sleep = kwargs.pop("sleep", None) or clock.sleep
    began = clock.now()
    result = side_resources.survey(tag, not_before=not_before, clock=clock.now, sleep=sleep, **kwargs)
    return result, clock, began


def _command_listing(tag: str, instance: Path) -> dict[str, Any]:
    done = subprocess.run(
        [sys.executable, "-m", "tools.stage3.side_resources", "--tag", tag, "--instance", str(instance)],
        cwd=str(REPO_ROOT), env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}, capture_output=True, text=True,
        timeout=180,
    )
    try:
        document = json.loads(done.stdout)
    except ValueError:
        pytest.fail(f"唯讀命令的 stdout 不是一份 JSON：rc={done.returncode} stdout={done.stdout[-500:]!r} "
                    f"stderr={done.stderr[-500:]!r}")
    assert isinstance(document, dict)
    return document


def _left_behind(problems: Any) -> list[str]:
    return [problem for problem in problems if str(problem).startswith("side resources left behind")]


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("cell", ["tagged", "same_name_no_tag", "other_side_tag", "exits_in_time"])
def test_survey_uses_tag_not_names(tmp_path, cell):
    from tools.stage3 import release_check

    boot_before = release_check.boot_ticks_now()
    assert boot_before is not None
    tag = secrets.token_hex(8)
    other_tag = secrets.token_hex(8)
    instance = tmp_path / "instance"
    instance.mkdir()
    children = _Children()
    try:
        own = children.spawn(tag)
        noise: list[subprocess.Popen] = []
        if cell in ("same_name_no_tag", "exits_in_time"):
            noise.append(children.spawn(None))
        if cell in ("other_side_tag", "exits_in_time"):
            noise.append(children.spawn(other_tag))

        if cell == "exits_in_time":
            clock = FakeClock()
            slept: list[float] = []

            def sleep(seconds: float) -> None:
                clock.sleep(seconds)
                slept.append(seconds)
                if len(slept) == 1:
                    # 第一次輪詢間隔內，本側行程自然結束（關閉它的 stdin，不是被殺）。
                    assert own.stdin is not None
                    own.stdin.close()
                    own.wait(timeout=60)

            survey, clock, began = _survey(tag, not_before=boot_before, clock=clock, sleep=sleep)
            assert own.returncode == 0, "本側行程應是自然結束，不是被 runner 殺掉"
            assert list(survey.processes) == []
            assert _left_behind(survey.problems) == []
            assert clock.now() - began < 10, "行程在寬限內結束就不該等滿 10 秒"
            assert all(child.poll() is None for child in noise), "其他行程不得被動到"
            return

        survey, clock, began = _survey(tag, not_before=boot_before)
        listed = list(survey.processes)
        assert [item["pid"] for item in listed] == [own.pid], "只列出帶本側標記的行程"
        entry = listed[0]
        assert entry["starttime"] == _starttime(own.pid) and entry["starttime"] > 0
        assert entry["exe"] == os.readlink(f"/proc/{own.pid}/exe")
        assert entry["name"] == Path(f"/proc/{own.pid}/comm").read_text(encoding="utf-8").strip()
        # 同名行程：名稱、映像都相同，只有標記不同；清單不受名稱影響。
        for child in noise:
            assert Path(f"/proc/{child.pid}/comm").read_text(encoding="utf-8") == \
                Path(f"/proc/{own.pid}/comm").read_text(encoding="utf-8")
        residue = _left_behind(survey.problems)
        assert len(residue) == 1 and LEFT_BEHIND.fullmatch(residue[0]) and LEFT_BEHIND.fullmatch(residue[0]).group(2) == "1", \
            survey.problems
        waited = clock.now() - began
        assert 10 <= waited <= 15, f"行程沒有結束時應輪詢滿 10 秒（實際 {waited}）"

        # 唯讀命令印出同一份清單；runner 全程不送訊號，行程都還活著。
        document = _command_listing(tag, instance)
        assert sorted(document["processes"], key=lambda item: item["pid"]) == \
            sorted(listed, key=lambda item: item["pid"])
        assert all(child.poll() is None for child in children.items), "清點不得殺任何行程"
    finally:
        children.close()


# ---------------------------------------------------------------- E-10：合成 /proc


NOT_BEFORE = 1000
OLD = 500
NEW = 2000


def _proc_entry(
    root: Path,
    pid: int,
    *,
    threads: dict[int, str] | None = None,
    starttime: int = NEW,
    environ: str = "plain",
    exe: bool = True,
    comm: str = "daemon",
) -> Path:
    """合成一個與本測試同 UID 的行程目錄；``threads`` 是 task/ 內各執行緒的狀態（主執行緒的狀態寫進行程 stat）。"""
    threads = threads or {pid: "S"}
    process = root / str(pid)
    process.mkdir(parents=True)
    euid = os.geteuid()
    (process / "status").write_text(f"Name:\t{comm}\nUid:\t{euid} {euid} {euid} {euid}\n", encoding="utf-8")
    (process / "cmdline").write_bytes(b"/usr/bin/daemon\0" if exe else b"")
    (process / "stat").write_text(
        f"{pid} ({comm}) {threads[pid]} 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 {starttime} 1000000 100\n",
        encoding="utf-8",
    )
    (process / "task").mkdir()
    for tid, state in threads.items():
        thread = process / "task" / str(tid)
        thread.mkdir()
        (thread / "stat").write_text(
            f"{tid} ({comm}) {state} 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 {starttime} 0 0\n",
            encoding="utf-8",
        )
    if exe:
        os.symlink(sys.executable, process / "exe")
    target = process / "environ"
    if environ == "plain":
        target.write_bytes(b"HOME=/nonexistent\0")
    elif environ == "empty":
        target.write_bytes(b"")          # 殭屍行程的核心行為：讀得到、但沒有內容
    elif environ == "loop":
        os.symlink("environ", target)    # 開啟時 ELOOP
    elif environ == "dir":
        target.mkdir()                   # 讀取時 EISDIR
    elif environ == "denied":
        target.write_bytes(b"")
        target.chmod(0)                  # 非 root 時 EACCES
    else:  # pragma: no cover - 測試自己的輸入錯誤
        raise ValueError(environ)
    return process


def _unreadable_modes() -> list[str]:
    """環境檔讀不到的幾種方式；``denied`` 需要非 root（root 讀得到 chmod 0 的檔案）。"""
    return ["loop", "dir"] + (["denied"] if os.geteuid() != 0 else [])


def _assert_unavailable(survey: Any, label: str) -> None:
    problems = list(survey.problems)
    assert problems, f"{label}：查不清楚不得當成乾淨"
    assert all(UNAVAILABLE.fullmatch(str(problem)) for problem in problems), (label, problems)


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "cell",
    ["docker_failed", "new_unreadable_process", "old_unreadable_process", "zombie", "zombie_leader_live_thread"],
)
def test_survey_unknown_is_not_clean(tmp_path, cell):
    tag = secrets.token_hex(8)

    def survey_of(root: Path, **kwargs: Any) -> Any:
        survey, _clock, _began = _survey(tag, not_before=NOT_BEFORE, proc_root=root, **kwargs)
        return survey

    if cell == "docker_failed":
        calls: list[list[str]] = []

        def docker(rc: int, *, raises: BaseException | None = None, timed_out: bool = False):
            def run(argv, **kwargs):
                calls.append(list(argv))
                if raises is not None:
                    raise raises
                empty: Any = b"" if kwargs.get("bytes_output") else ""
                return CmdResult(rc=rc, stdout=empty, stderr=empty, elapsed_s=0.0, timed_out=timed_out)

            return run

        empty_proc = tmp_path / "proc"
        empty_proc.mkdir()
        # 對照：docker 回 0、沒有輸出 → 乾淨（證明 docker 命令確實被呼叫、且乾淨路徑存在）。
        clean = survey_of(empty_proc, containers=True, run=docker(0))
        assert list(clean.problems) == [] and list(clean.processes) == []
        assert calls and Path(calls[0][0]).name == "docker" and tag in " ".join(calls[0]), calls
        for label, run in (("rc1", docker(1)), ("missing", docker(0, raises=FileNotFoundError("docker"))),
                           ("timeout", docker(-1, timed_out=True))):
            _assert_unavailable(survey_of(empty_proc, containers=True, run=run), f"docker_failed/{label}")
        return

    if cell == "new_unreadable_process":
        for mode in _unreadable_modes():
            root = tmp_path / f"proc-{mode}"
            root.mkdir()
            _proc_entry(root, 4001, environ=mode, starttime=NEW)                 # 本側開始後才啟動、環境讀不到
            _proc_entry(root, 4009, environ="plain", starttime=NEW)              # 對照：讀得到、沒有標記
            _assert_unavailable(survey_of(root), f"new_unreadable_process/{mode}")
        return

    if cell == "old_unreadable_process":
        for mode in _unreadable_modes():
            root = tmp_path / f"proc-{mode}"
            root.mkdir()
            _proc_entry(root, 4001, environ=mode, starttime=OLD)                 # 本側開始前就在，不可能帶本側標記
            _proc_entry(root, 4009, environ="plain", starttime=NEW)
            survey = survey_of(root)
            assert list(survey.problems) == [], (mode, list(survey.problems))
            assert list(survey.processes) == []
        return

    if cell == "zombie":
        # 全部執行緒都是 Z 或 X 的行程沒有記憶體與環境：略過，不影響結果。
        for index, threads in enumerate(({4002: "Z"}, {4002: "Z", 4003: "Z"}, {4002: "Z", 4003: "X"})):
            for mode in ("empty", "loop"):
                root = tmp_path / f"proc-{index}-{mode}"
                root.mkdir()
                _proc_entry(root, 4002, threads=threads, environ=mode, exe=False, starttime=NEW)
                survey = survey_of(root)
                assert list(survey.problems) == [], (threads, mode, list(survey.problems))
                assert list(survey.processes) == []
        return

    # zombie_leader_live_thread：主執行緒是 Z、其他執行緒仍在跑的行程還可能握著資源（與 release_check 規則 Z1、Z2 一致）。
    # 核心對它的 environ 讀得到但沒有內容，單看環境認不出是不是本側 → 不得略過：回「查不清楚」或列入殘留。
    for state in ("S", "R", "D", "T"):
        for mode in ("empty", "loop"):
            root = tmp_path / f"proc-{state}-{mode}"
            root.mkdir()
            _proc_entry(root, 4002, threads={4002: "Z", 4003: state}, environ=mode, exe=False, starttime=NEW)
            survey = survey_of(root)
            problems = [str(problem) for problem in survey.problems]
            assert problems, f"leader 殭屍但執行緒 {state} 還在跑（environ={mode}）：不得被略過"
            assert all(UNAVAILABLE.fullmatch(problem) or LEFT_BEHIND.fullmatch(problem) for problem in problems), problems
