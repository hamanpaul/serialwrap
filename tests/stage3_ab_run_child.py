"""``tests/test_stage3_cli_ab_run.py`` 情況表 E-4 的子行程（不是測試檔，只供該測試以子行程執行）。

以正式命令列入口 ``tools.stage3.__main__.main(["ab-run", ...])`` 驅動**真正的** ``ab_runner.run_ab``；只有
``run_ab`` 的外部相依（命令、背景程序、釋放探測、時鐘）由 L1.5 替身（``fakes_suites``）取代，且替換點攔在
``run_ab`` 的呼叫端：本檔把 ``ab_runner.run_ab`` 換成「補上替身參數後呼叫原函式」的包裝，命令列入口自己
不知道替身存在。

與父行程用兩條管線同步，不用睡眠：

- ``SW_E4_NOTIFY_FD``：子→父，一行一個事件。``suite-ready``（A 側 suite 正在跑）、``cleanup``（第一個訊號
  已轉成中斷，``run_ab`` 進入收尾，第一次釋放探測）。
- ``SW_E4_GO_FD``：父→子，一個位元組。第一次 ``suite-ready`` 後子行程阻塞在讀這條管線，由父行程送出的**第一個
  OS 訊號**中斷；``cleanup`` 後再阻塞一次，父行程先送**第二個 OS 訊號**，再寫入位元組放行。

第二個訊號若打斷了收尾（處理器又拋出 ``KeyboardInterrupt``），阻塞點會看見並在工作目錄留下
``second-interrupt`` 標記。

子行程建立的 ``/tmp/sw-ab-*`` RUN_DIR 由 ``dut_state.tempfile`` 的記錄包裝逐筆寫進 ``run-dirs.txt``，
讓父行程只對自己的目錄做檢查與清除（不掃描 ``/tmp``，同機其他執行不受影響）。

結束碼：命令列入口回傳的值；入口讓例外逸出時為 99，並在 stderr 寫出型別名稱。
"""

from __future__ import annotations

import os
import signal
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

ONE_ROUND = {"reverify.enabled": False}
NOT_BEFORE = 123456


def _restore_default_dispositions() -> None:
    # 啟動環境（nohup、背景工作）可能讓這幾個訊號被忽略並被子行程繼承；E-4 要驗證的是命令列入口自己裝的處理器。
    signal.signal(signal.SIGINT, signal.default_int_handler)
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    signal.signal(signal.SIGHUP, signal.SIG_DFL)


class _RunDirRecorder:
    """記錄 ``dut_state`` 經 ``tempfile.mkdtemp`` 建立的目錄（逐筆寫檔，行程被殺也留得下）。"""

    def __init__(self, record: Path) -> None:
        self._record = record

    def __getattr__(self, name: str):
        return getattr(tempfile, name)

    def mkdtemp(self, *args, **kwargs):
        created = tempfile.mkdtemp(*args, **kwargs)
        with open(self._record, "a", encoding="utf-8") as handle:
            handle.write(created + "\n")
        return created


def main() -> int:
    work = Path(sys.argv[1])
    notify_fd = int(os.environ["SW_E4_NOTIFY_FD"])
    go_fd = int(os.environ["SW_E4_GO_FD"])
    _restore_default_dispositions()

    import fakes_suites as fs
    import stage3_fakes as fakes
    from tools.stage3 import ab_runner, dut_state, release_check

    work.mkdir(parents=True, exist_ok=True)
    out_dir = work / "out"
    env = fs.ab_env(work / "env", denominator="fixture-small", **ONE_ROUND)
    ab_runner._harness_identity = lambda: ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0)
    release_check.boot_ticks_now = lambda: NOT_BEFORE
    dut_state.tempfile = _RunDirRecorder(work / "run-dirs.txt")

    state = {"delivered": False, "announced": False}

    def notify(word: str) -> None:
        os.write(notify_fd, (word + "\n").encode("ascii"))

    def mark(name: str) -> None:
        (work / name).write_text("1", encoding="utf-8")

    def suite_ready(phase, argv, call_env, side, round_, run_index) -> None:
        if side != "A" or round_ != 1 or state["delivered"]:
            return
        try:
            notify("suite-ready")   # 放在 try 內：父行程一收到就送訊號，可能落在通知返回之前
            os.read(go_fd, 1)       # 父行程送第一個 OS 訊號：處理器在這裡拋出 KeyboardInterrupt
        except KeyboardInterrupt:
            state["delivered"] = True
            raise
        mark("first-signal-not-delivered")

    env.functest.before_command_effect = suite_ready

    class HandshakeProbe(fs.RecordingProbe):
        def _gate(self) -> None:
            if state["delivered"] and not state["announced"]:
                state["announced"] = True
                notify("cleanup")
                try:
                    os.read(go_fd, 1)
                    for _ in range(1000):   # 延遲到達的訊號處理器在這幾個位元組碼之間執行
                        pass
                except KeyboardInterrupt:
                    mark("second-interrupt")
                    raise

        def pids_by_exe(self, match_paths):
            self._gate()
            return super().pids_by_exe(match_paths)

        def scan_by_exe(self, match_paths, *, not_before, image_checked=False):
            # 簽章要和 release_check 的探測介面一致：少一個參數時呼叫端會把 TypeError 吞成「查不清楚」，
            # 這個函式本體不會執行，子行程也就永遠送不出 cleanup。
            self._gate()
            return super().scan_by_exe(match_paths, not_before=not_before, image_checked=image_checked)

    probe = HandshakeProbe()
    clock = fakes.FakeClock()
    real_run_ab = ab_runner.run_ab

    def run_ab_with_fakes(manifest_path, *, out_dir, repo_root, **kwargs):
        return real_run_ab(
            manifest_path, out_dir=out_dir, repo_root=repo_root, run=env.runner, spawn=env.runner.spawn,
            probe=probe, clock=clock.now, sleep=clock.sleep, now=clock.iso, **kwargs,
        )

    ab_runner.run_ab = run_ab_with_fakes
    import tools.stage3.__main__ as cli

    if hasattr(cli, "run_ab"):          # 入口若在模組層以 ``from ... import run_ab`` 取得，也要換在它的呼叫端
        cli.run_ab = run_ab_with_fakes
    argv = ["ab-run", "--manifest", str(env.manifest), "--out-dir", str(out_dir), "--repo-root", str(env.repo)]
    try:
        with env.frozen_checks():
            return cli.main(argv)
    except BaseException as exc:  # noqa: BLE001 - 入口讓例外逸出本身就是失敗，回報型別供父行程判讀
        print(f"main leaked {type(exc).__name__}", file=sys.stderr)
        return 99


if __name__ == "__main__":
    sys.exit(main())
