"""T6-2 L2／L3 接線 PR E 補充測試：紅燈測試（E-1～E-10）沒有涵蓋到的實作面。

- ``side_resources``：輸入驗證（標記格式、起點時間）、docker 有殘留與輸出格式不符、tmux 伺服器（監聽中、socket 檔殘留但
  沒人聽、不存在、路徑過長）、來源報告目錄與帳密檔（只認本側標記、不跟隨連結）、唯讀命令的標記與實例根核對。
- ``ab-run``：``HarnessError`` 的 detail 含路徑時不印出；各種結束路徑（含例外、第一個訊號中斷）都還原處理器。
- ``proc.run_cmd``：``pass_fds`` 在預設與寬限兩條路徑都真的交給子行程；``stop_grace_s`` 型別檢查。

只用假時鐘或自己建立、自己收乾淨的短命資源（TMPDIR 下的 Unix socket、子行程）。
"""

from __future__ import annotations

import io
import json
import os
import signal
import socket
import sys
from pathlib import Path
from typing import Any

import pytest

from stage3_fakes import FakeClock
from tools.stage3 import ab_runner
from tools.stage3.proc import CmdResult
from tools.stage3.reason_codes import HarnessError

# tmux 只當 argv 字串與替身比對；tmux 伺服器以自建的 Unix socket 監聽器代替，從不啟動 tmux。
RESOURCE_AUDIT_WAIVERS = {"interactive_desktop": "只把 tmux 當 argv 字串與替身比對；伺服器以自建的 Unix socket 代替，從不啟動 tmux"}

TAG = "0123456789abcdef"
OTHER = "fedcba9876543210"


def _survey(proc_root: Path, **kwargs: Any) -> Any:
    from tools.stage3 import side_resources

    clock = FakeClock()
    kwargs.setdefault("not_before", 0)
    return side_resources.survey(kwargs.pop("tag", TAG), proc_root=proc_root, clock=clock.now, sleep=clock.sleep,
                                 **kwargs)


def _empty_proc(tmp_path: Path) -> Path:
    root = tmp_path / "proc"
    root.mkdir()
    return root


# ---------------------------------------------------------------- side_resources：輸入驗證與 docker


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_survey_bad_inputs_are_not_clean(tmp_path):
    root = _empty_proc(tmp_path)
    assert list(_survey(root).problems) == []          # 對照：合法輸入、空的 /proc → 乾淨
    for bad_tag in ("", "XYZ", TAG.upper(), TAG + "0", "../" + TAG[3:]):
        survey = _survey(root, tag=bad_tag)
        assert list(survey.problems) == ["side resource scan unavailable (tag)"], bad_tag
        assert list(survey.processes) == []
    for bad in (-1, True, "5", 1.5):
        survey = _survey(root, not_before=bad)
        assert list(survey.problems) == ["side resource scan unavailable (processes)"], bad
    # 沒有起點時間（None）＝不做時間篩選，仍然掃描。
    assert list(_survey(root, not_before=None).problems) == []
    # /proc 根目錄讀不到（不存在）不是「沒有行程」。
    missing = _survey(tmp_path / "no-such-proc")
    assert list(missing.problems) == ["side resource scan unavailable (processes)"]


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_survey_docker_residue_and_bad_rows(tmp_path):
    root = _empty_proc(tmp_path)
    calls: list[list[str]] = []

    def docker(containers: str, networks: str):
        def run(argv, **kwargs):
            calls.append(list(argv))
            text = networks if argv[1] == "network" else containers
            return CmdResult(rc=0, stdout=text, stderr="", elapsed_s=0.0, timed_out=False)

        return run

    rows = f"c1\tsw-rt-{TAG}-a\nc2\tsw-rt-{TAG}-b\n\n"
    survey = _survey(root, containers=True, run=docker(rows, f"n1\tnet-{TAG}\n"))
    assert [item["id"] for item in survey.containers] == ["c1", "c2"]
    assert [item["id"] for item in survey.networks] == ["n1"]
    assert list(survey.problems) == ["side resources left behind (containers:2)",
                                     "side resources left behind (networks:1)"]
    assert all(call[0] == "docker" and any(TAG in token for token in call) for call in calls)
    # 只讀命令：沒有 rm、kill 之類的動詞。
    assert not [call for call in calls if {"rm", "kill", "stop", "prune"} & set(call)]

    # 名稱不含標記、缺欄位：輸出格式不符一律查不清楚，不當成沒有。
    for bad in (f"c1\tsomebody-else\n", "c1\n", f"\t{TAG}\n"):
        survey = _survey(root, containers=True, run=docker(bad, ""))
        assert list(survey.problems) == ["side resource scan unavailable (containers)"], bad
        assert list(survey.containers) == []


# ---------------------------------------------------------------- side_resources：tmux


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_survey_tmux_server(tmp_path):
    root = _empty_proc(tmp_path)
    live = tmp_path / "live.sock"
    stale = tmp_path / "stale.sock"
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    gone = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        listener.bind(str(live))
        listener.listen(128)                       # 不 accept：待連線佇列要夠大，容納輪詢期間的每一次連線
        gone.bind(str(stale))
        gone.close()                               # 檔案留著、沒人在聽
        asked: list[list[str]] = []

        def tmux(argv, **kwargs):
            asked.append(list(argv))
            return CmdResult(rc=0, stdout="alpha\nbeta\n", stderr="", elapsed_s=0.0, timed_out=False)

        survey = _survey(root, tmux_sockets=[live, stale, tmp_path / "missing.sock"], run=tmux)
        assert [(item["socket"], item["pid"], item["sessions"]) for item in survey.tmux] == \
            [(str(live), os.getpid(), ["alpha", "beta"])]
        assert list(survey.problems) == ["side resources left behind (tmux:1)"]
        assert asked and asked[0][:3] == ["tmux", "-S", str(live)] and "list-sessions" in asked[0]

        # session 名稱查不到不影響「有伺服器」的判定。
        def broken(argv, **kwargs):
            return CmdResult(rc=1, stdout="", stderr="", elapsed_s=0.0, timed_out=False)

        survey = _survey(root, tmux_sockets=[live], run=broken)
        assert [item["sessions"] for item in survey.tmux] == [None]
        assert list(survey.problems) == ["side resources left behind (tmux:1)"]
    finally:
        listener.close()

    # 沒有伺服器：socket 檔殘留或不存在都乾淨；路徑過長連不上，查不清楚。
    assert list(_survey(root, tmux_sockets=[live, stale, tmp_path / "missing.sock"]).problems) == []
    survey = _survey(root, tmux_sockets=["/tmp/" + "x" * 300])
    assert list(survey.problems) == ["side resource scan unavailable (tmux)"]


# ---------------------------------------------------------------- side_resources：來源報告目錄與帳密檔


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_survey_report_dirs_and_credentials(tmp_path):
    root = _empty_proc(tmp_path)
    reports = tmp_path / "reports"
    own = reports / f"tp-20261223-{TAG}"
    (own / "f10-case").mkdir(parents=True)
    other = reports / f"tp-20261223-{OTHER}"
    other.mkdir()
    (other / "creds.env").write_text("x", encoding="utf-8")                 # 別側的帳密檔：不是本側
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    (elsewhere / "creds.env").write_text("x", encoding="utf-8")
    os.symlink(elsewhere, reports / f"tp-1-{TAG}")                           # 連結：不跟隨、不列出
    (reports / f"tp-2-{TAG}").write_text("not a directory", encoding="utf-8")
    (reports / f"not-a-report-{TAG}").mkdir()                                # 名稱不是 tp-*：不是來源報告目錄

    survey = _survey(root, report_roots=[reports])
    assert list(survey.report_dirs) == [str(own)]
    assert list(survey.credentials) == []
    assert list(survey.problems) == [], "來源報告目錄本身不算殘留"

    (own / "f10-case" / "creds.env").write_text("secret-not-read", encoding="utf-8")
    survey = _survey(root, report_roots=[reports, tmp_path / "no-such-root"])
    assert list(survey.credentials) == [str(own / "f10-case" / "creds.env")]
    assert list(survey.problems) == ["side resources left behind (credentials:1)"]
    assert "secret-not-read" not in json.dumps(survey.document()), "只記路徑，不記內容"

    # 報告根目錄不是目錄（讀不了）→ 查不清楚。
    blocker = tmp_path / "blocker"
    blocker.write_text("file", encoding="utf-8")
    assert list(_survey(root, report_roots=[blocker]).problems) == ["side resource scan unavailable (credentials)"]


# ---------------------------------------------------------------- side_resources：唯讀命令


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_listing_command_checks_instance_tag(tmp_path, capsys):
    from tools.stage3 import side_resources

    instance = tmp_path / "instance"
    instance.mkdir()
    (instance / "resource-tag.txt").write_text(OTHER + "\n", encoding="utf-8")
    capsys.readouterr()
    assert side_resources.main(["--tag", TAG, "--instance", str(instance)]) == 2
    captured = capsys.readouterr()
    assert captured.out == "" and "does not match" in captured.err
    assert side_resources.main(["--tag", "nope", "--instance", str(instance)]) == 2
    assert capsys.readouterr().out == ""

    (instance / "resource-tag.txt").write_text(TAG + "\n", encoding="utf-8")
    code = side_resources.main(["--tag", TAG, "--instance", str(instance), "--not-before", "0"])
    document = json.loads(capsys.readouterr().out)
    assert code in (0, 3) and document["tag"] == TAG and document["instance"] == str(instance)
    assert (code == 0) == (document["problems"] == [])


# ---------------------------------------------------------------- ab-run：受控輸出與處理器還原


def _drive(monkeypatch, tmp_path, behave) -> tuple[Any, str, str]:
    import tools.stage3.__main__ as cli

    manifest = tmp_path / "ab-manifest.json"
    manifest.write_text("{}\n", encoding="utf-8")
    (tmp_path / "repo").mkdir(exist_ok=True)

    def fake_run_ab(manifest_path, *, out_dir, repo_root, **kwargs):
        return behave()

    monkeypatch.setattr(ab_runner, "run_ab", fake_run_ab)
    out, err = io.StringIO(), io.StringIO()
    monkeypatch.setattr(sys, "stdout", out)
    monkeypatch.setattr(sys, "stderr", err)
    code = cli.main(["ab-run", "--manifest", str(manifest), "--out-dir", str(tmp_path / "out"),
                     "--repo-root", str(tmp_path / "repo")])
    return code, out.getvalue(), err.getvalue()


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_ab_run_harness_detail_is_controlled(monkeypatch, tmp_path):
    def raising(detail: str):
        def behave():
            raise HarnessError("HARNESS_MANIFEST_INVALID", detail)

        return behave

    code, out, err = _drive(monkeypatch, tmp_path, raising("out_dir not secured: PermissionError"))
    assert (code, out) == (2, "")
    assert err.strip() == "HARNESS_MANIFEST_INVALID: out_dir not secured: PermissionError"
    for detail in ("bad /srv/private/stage3 password=hunter2", "C:\\secret\\dir", "quote 'x'", "x" * 500, "含中文"):
        code, out, err = _drive(monkeypatch, tmp_path, raising(detail))
        assert (code, out) == (2, "")
        assert err.strip() == "HARNESS_MANIFEST_INVALID: <withheld>", detail
    code, out, err = _drive(monkeypatch, tmp_path, raising(""))
    assert (code, err.strip()) == (2, "HARNESS_MANIFEST_INVALID")


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("how", ["runtime", "harness", "exit0", "interrupt", "first_signal", "pass"])
def test_ab_run_always_restores_handlers(monkeypatch, tmp_path, how):
    watched = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
    saved = {sig: signal.getsignal(sig) for sig in watched}
    try:
        signal.signal(signal.SIGINT, signal.default_int_handler)
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        signal.signal(signal.SIGHUP, signal.SIG_DFL)
        before = {sig: signal.getsignal(sig) for sig in watched}

        def behave():
            if how == "runtime":
                raise RuntimeError("boom")
            if how == "harness":
                raise HarnessError("HARNESS_MANIFEST_INVALID", "x")
            if how == "exit0":
                raise SystemExit(0)
            if how == "interrupt":
                raise KeyboardInterrupt
            if how == "first_signal":
                signal.raise_signal(signal.SIGHUP)       # 轉成 KeyboardInterrupt，沒有被任何人接住
                raise AssertionError("signal did not interrupt")
            return ab_runner.AbRunResult(verdict="PASS", reason_code=None, manifest_sha256="a" * 64, sides=(),
                                         rounds=(), report_path=tmp_path / "out" / "ab-report.json")

        code, out, err = _drive(monkeypatch, tmp_path, behave)
        after = {sig: signal.getsignal(sig) for sig in watched}
    finally:
        for sig, handler in saved.items():
            signal.signal(sig, handler)
    assert code == {"runtime": 1, "harness": 2, "exit0": 1, "interrupt": 130, "first_signal": 130, "pass": 0}[how]
    assert after == before
    assert ("Traceback" not in err) and ("boom" not in err)


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("after", [1, 2, 3])
def test_ab_run_restores_when_install_is_interrupted(monkeypatch, tmp_path, after):
    """第一個訊號落在「裝處理器」途中：``signal.signal`` 已生效、呼叫端還沒記下它回傳的舊處理器時被打斷，
    已經裝上的處理器仍須還原（還原清單要在安裝之前記好）。"""
    watched = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
    saved = {sig: signal.getsignal(sig) for sig in watched}
    real_signal = signal.signal
    try:
        real_signal(signal.SIGINT, signal.default_int_handler)
        real_signal(signal.SIGTERM, signal.SIG_DFL)
        real_signal(signal.SIGHUP, signal.SIG_DFL)
        before = {sig: signal.getsignal(sig) for sig in watched}
        installs = {"count": 0}

        def interrupting(number, handler):
            previous = real_signal(number, handler)
            if handler is not before[number]:
                installs["count"] += 1
                if installs["count"] == after:
                    raise KeyboardInterrupt            # 裝上之後、回到呼叫端之前被打斷
            return previous

        monkeypatch.setattr(signal, "signal", interrupting)
        code, out, err = _drive(monkeypatch, tmp_path, lambda: pytest.fail("run_ab 不該在安裝被打斷後執行"))
        monkeypatch.setattr(signal, "signal", real_signal)
        after_handlers = {sig: signal.getsignal(sig) for sig in watched}
    finally:
        for sig, handler in saved.items():
            real_signal(sig, handler)
    assert (code, out) == (130, "")
    assert after_handlers == before, "安裝途中被打斷時，已裝上的處理器必須還原"


# ---------------------------------------------------------------- proc.run_cmd：pass_fds 與參數檢查


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("grace", [0, 5])
def test_run_cmd_pass_fds_reaches_child(tmp_path, grace):
    from tools.stage3.proc import run_cmd

    code = "import os,sys\nfd=int(sys.argv[1])\ntry:\n    os.fstat(fd)\n    print('open')\nexcept OSError:\n    print('closed')\n"
    marker = os.open(tmp_path / "held", os.O_RDWR | os.O_CREAT)
    try:
        passed = run_cmd([sys.executable, "-c", code, str(marker)], timeout=60, stop_grace_s=grace,
                         pass_fds=(marker,))
        withheld = run_cmd([sys.executable, "-c", code, str(marker)], timeout=60, stop_grace_s=grace)
    finally:
        os.close(marker)
    assert (passed.rc, passed.stdout.strip()) == (0, "open")
    assert (withheld.rc, withheld.stdout.strip()) == (0, "closed"), "沒傳入的描述子不得外流"


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("bad", [-1, True, float("nan"), float("inf"), "5", None])
def test_run_cmd_rejects_bad_grace(bad):
    from tools.stage3.proc import run_cmd

    with pytest.raises(ValueError):
        run_cmd([sys.executable, "-c", "pass"], stop_grace_s=bad)
