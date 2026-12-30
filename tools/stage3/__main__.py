"""`python3 -m tools.stage3` 命令列入口：`retirement` 的兩個子命令、`ab-run` 與 `bench-dut`。

用法::

    python3 -m tools.stage3 retirement bundle-plan --stage <s> [--dev] [--metadata <檔>]
    python3 -m tools.stage3 retirement pre-rc-context --bundle <B 版本根> --platform linux|windows \\
        --run-id <id> --rc-tag <v1.0.0-rc.N> --out <檔>
    python3 -m tools.stage3 ab-run --manifest <檔> --out-dir <目錄> --repo-root <目錄>
    python3 -m tools.stage3 bench-dut reset|fingerprint --cli <檔> --endpoint <端點> --board <COM>=<板號> [--board ...]

- ``bundle-plan``：依 plan 的 bundle_plan 規則表，向 stdout 輸出緊湊 JSON（``ensure_ascii=False``、``sort_keys=True``）；
- ``pre-rc-context``：依 Stage 3 B 寫出預發佈 run-context 檔。這份檔不寫入證據索引，**不得作為出口證據**。
- ``ab-run``：執行 A/B（各層共用，T6-2 L2／L3 接線設計 §2.13）。stdout 只有一行 JSON（``verdict``、``reason_code``、
  ``report``、``manifest_sha256``）；stderr 只有原因碼與受控文字。

- ``bench-dut``：重開實機測試板並證明已重開，或讀取板子指紋；用法、時間上限與結束碼見 ``tools/stage3/bench_dut.py``。

``retirement`` 的結束碼：0 成功；2 輸入不合法或前置條件不成立（metadata 不可用、規則表拒絕、B 不是退役形狀、``SHA256SUMS`` 與實際檔案
不符、``run_id`` 等欄位格式不合）；1 其他失敗（寫檔失敗、內部錯誤）。stderr 只含受控文字，不含例外字串或絕對路徑。

``ab-run`` 的結束碼（CL）：

========================================  ======
``run_ab`` 正常返回且 PASS                 0
正常返回、其他判定                         3
``HarnessError``（沒有報告）               2
被中斷（``KeyboardInterrupt``）            130
其他例外，**包括** ``SystemExit(0)``       1
========================================  ======

磁碟上已有 PASS 報告、``run_ab`` 之後才拋例外時，結束碼仍不為 0（CL-2）。

**重複的 OS 訊號只送達一次（CL-3）。** 處理器在呼叫 ``run_ab`` 之前就裝好：SIGINT、SIGTERM、SIGHUP 的第一個轉成
``KeyboardInterrupt``，之後的只計數、不再中斷收尾；返回前還原處理器。啟動時 SIGHUP 已被忽略（``nohup``）就維持忽略。

- 「第一個」由一次不可分割的領號決定（``itertools.count`` 的 ``next`` 是單一 C 呼叫，訊號處理器無法從中間插入）：
  領到第 0 號者拋出中斷，其餘一律只計數；第二個訊號重入在處理器的任何位置，都吞不掉第一個中斷。
- 安裝、執行、解除武裝放在**同一個**受保護區間：區間結束時，處理器不是已解除武裝、就是已發出（唯一那一次）中斷，
  之後不會再有訊號從處理器拋出；因此第一個訊號落在安裝前以外的任何位置（含收尾的空隙）都只會讓流程進入還原，
  不會跳過還原，也不會讓例外逸出。
- 還原在區間之外、逐項冪等、被中斷就重做同一項（原處理器是會拋 ``KeyboardInterrupt`` 的預設值時，還原後立刻被
  打斷也要把剩下的做完）；SIGINT 最後還原，所以還原其他訊號期間到達的第二個 SIGINT 仍由還在位的處理器吃掉。
- 結束碼：區間內接到任何 ``KeyboardInterrupt`` 一律 130（被中斷的執行不會是 PASS），否則取 ``run_ab`` 的結果。
保證的範圍只有「經過這個命令列的執行、而且只有重複的 OS 訊號」；直接呼叫 ``run_ab``、其他來源的非同步例外、第一個
中斷落在哪個時刻，都不在保證內。被中斷的執行不會是 PASS，但**不代表硬體已收回**，要看報告的 ``release``、
``deactivation``、``resources``。代價：收尾期間 Ctrl-C 無效；真要強停可用 SIGKILL，再依清理程序處理。
"""

from __future__ import annotations

import argparse
import itertools
import json
import re
import signal
import sys
from pathlib import Path
from typing import Any, Sequence

from tools.stage3 import retirement
from tools.stage3.reason_codes import HarnessError
from tools.stage3.safe_text import exception_label

EXIT_OK = 0
EXIT_FAILURE = 1
EXIT_INPUT = 2
EXIT_VERDICT = 3          # ab-run：正常返回但判定不是 PASS
EXIT_INTERRUPTED = 130    # ab-run：被中斷（128 + SIGINT）

# stderr 只印受控文字：HarnessError 的 detail 必須是短的可印 ASCII、不含路徑分隔字元或引號，否則以 <withheld> 取代。
_CONTROLLED_DETAIL = re.compile(r"[A-Za-z0-9 _.:()=,;+-]{0,200}")
_WITHHELD = "<withheld>"


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="python3 -m tools.stage3", description="Stage 3 測試工具")
    groups = parser.add_subparsers(dest="group", required=True)
    group = groups.add_parser("retirement", help="Python daemon 退役相關工具")
    actions = group.add_subparsers(dest="action", required=True)

    plan = actions.add_parser("bundle-plan", help="輸出 bundle_plan 規則表的結果（JSON）")
    plan.add_argument("--stage", required=True, choices=retirement.PLAN_STAGES)
    plan.add_argument("--dev", action="store_true", help="開發建置（含 test-fakes）")
    plan.add_argument("--metadata", type=Path, default=retirement.RETIREMENT_PATH, help="退役 metadata（預設為 repo 內的檔）")

    context = actions.add_parser("pre-rc-context", help="依 Stage 3 B 寫出預發佈 run-context（不得作為出口證據）")
    context.add_argument("--bundle", required=True, type=Path, help="B 的版本根（含 release-manifest.json）")
    context.add_argument("--platform", required=True, choices=("linux", "windows"))
    context.add_argument("--run-id", required=True)
    context.add_argument("--rc-tag", required=True)
    context.add_argument("--out", required=True, type=Path)

    ab_run = groups.add_parser("ab-run", help="執行 A/B（各層共用）；stdout 一行 JSON，結束碼見模組說明")
    ab_run.add_argument("--manifest", required=True, type=Path, help="A/B manifest 檔")
    ab_run.add_argument("--out-dir", required=True, type=Path, help="輸出目錄（報告與證據）")
    ab_run.add_argument("--repo-root", required=True, type=Path, help="凍結的 repo 根目錄")

    bench_dut = groups.add_parser("bench-dut", help="實機測試板的重開與指紋（供 A/B manifest 使用）")
    bench_dut.add_argument("action", choices=("reset", "fingerprint"))
    bench_dut.add_argument("--cli", required=True, help="本側 serialwrap 執行檔")
    bench_dut.add_argument("--endpoint", required=True, help="本側隔離 daemon 的端點")
    bench_dut.add_argument("--board", required=True, action="append", dest="boards", help="COM 名稱與預期板號，例如 COM0=<板號>；可重複")
    return parser


def _compact(document: object) -> str:
    return json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


class _SignalGate:
    """CL-3：第一個到達的訊號（不論種類）轉成 ``KeyboardInterrupt``，之後的只計數；``disarm`` 後一律只計數。

    「第一個」以一次不可分割的領號決定：``next(itertools.count)`` 是單一 C 呼叫，Python 層的訊號處理器不會在它
    中間重入；領號結果放在區域變數，之後再有訊號重入也不會改變「本次是不是第一個」的判斷（不再重讀共用計數）。
    """

    def __init__(self) -> None:
        self._tickets = itertools.count()
        self.armed = True

    def __call__(self, signum: int, frame: Any) -> None:
        first = next(self._tickets) == 0
        if first and self.armed:
            raise KeyboardInterrupt

    def disarm(self) -> None:
        self.armed = False


def _watched_signals() -> list[int]:
    """要接管的訊號；平台沒有的（例如 Windows 的 SIGHUP）略過。啟動時 SIGHUP 已被忽略（nohup）就維持忽略。"""
    watched: list[int] = []
    for name in ("SIGINT", "SIGTERM", "SIGHUP"):
        number = getattr(signal, name, None)
        if number is None:
            continue
        if name == "SIGHUP" and signal.getsignal(number) == signal.SIG_IGN:
            continue
        watched.append(number)
    return watched


def _install(gate: _SignalGate, saved: list[tuple[int, Any]]) -> None:
    """先記下原本的處理器、再逐一裝上；記錄在裝之前完成，裝的途中被打斷時也一定能還原。"""
    numbers = _watched_signals()
    saved.extend((number, signal.getsignal(number)) for number in numbers)
    for number in numbers:
        try:
            signal.signal(number, gate)
        except ValueError:
            saved.clear()     # 不在主執行緒：訊號本來就不會送到這裡，沒有東西要保護，也沒有東西要還原
            return


def _restore(saved: list[tuple[int, Any]]) -> None:
    """逐項還原並從清單移除；冪等，被中斷就重做同一項。

    SIGINT 最後還原：它的原處理器通常是會拋 ``KeyboardInterrupt`` 的預設值，一還原，還原途中到達的第二個 SIGINT
    就會直接中斷剩下的動作；放最後則其他訊號還原時 SIGINT 仍由（已解除武裝的）處理器只計數。最後一項還原後若
    立刻被原處理器打斷，還原已經生效，重做同一項無害，直到不再被打斷為止。
    """
    saved.sort(key=lambda item: item[0] == signal.SIGINT)      # False 排前面，SIGINT 排最後；穩定排序保留其餘順序
    while saved:
        number, previous = saved[0]
        try:
            signal.signal(number, previous if previous is not None else signal.SIG_DFL)
        except KeyboardInterrupt:
            continue
        except (ValueError, OSError):
            pass                                                # 不在主執行緒等：沒有東西可還原
        saved.pop(0)


def _controlled(detail: object) -> str:
    return detail if isinstance(detail, str) and _CONTROLLED_DETAIL.fullmatch(detail) else _WITHHELD


def _ab_run(args: argparse.Namespace) -> int:
    """執行 ``run_ab`` 並依結果回傳結束碼（CL）；任何例外都不往外傳，訊息只有原因碼與受控文字。"""
    from tools.stage3 import ab_runner     # 延遲載入：其他子命令不需要這個大模組；測試替身攔在 ab_runner.run_ab

    def execute() -> int:
        try:
            result = ab_runner.run_ab(args.manifest, out_dir=args.out_dir, repo_root=args.repo_root)
            summary = {
                "manifest_sha256": result.manifest_sha256,
                "reason_code": result.reason_code,
                "report": str(result.report_path),
                "verdict": result.verdict,
            }
            print(_compact(summary))
            return EXIT_OK if result.verdict == "PASS" else EXIT_VERDICT
        except HarnessError as failure:
            code, detail = failure.code, _controlled(failure.detail)
            print(f"{code}: {detail}" if detail else code, file=sys.stderr)
            return EXIT_INPUT
        except KeyboardInterrupt:
            print("interrupted", file=sys.stderr)
            return EXIT_INTERRUPTED
        except BaseException as failure:  # noqa: BLE001 - CLI 邊界：含 SystemExit（不論退出碼）一律是失敗，只印型別名稱
            print(f"internal failure: {exception_label(failure)}", file=sys.stderr)
            return EXIT_FAILURE

    # 受保護區間（安裝、執行、解除武裝）：處理器最多只會發出一次中斷（領到第 0 號者），而它只可能在區間內拋出——
    # 安裝之前處理器還沒裝，區間結束時處理器已解除武裝或已發出中斷。所以第一個訊號落在哪一行都被下面的
    # ``except`` 接住，之後的收尾不會再被處理器打斷。
    gate = _SignalGate()
    saved: list[tuple[int, Any]] = []
    code = EXIT_FAILURE
    interrupted = False
    try:
        try:
            _install(gate, saved)
            code = execute()
            gate.disarm()              # 還原期間到達的訊號只計數，不再拋出
        except KeyboardInterrupt:
            interrupted = True         # 區間內接到的任何中斷（含處理器裝上之前、原處理器拋出的）：收尾後回 130
    finally:
        gate.disarm()                  # 未預期的例外離開區間時也要解除武裝並還原（冪等）
        _restore(saved)
    return EXIT_INTERRUPTED if interrupted else code


def _run(args: argparse.Namespace) -> int:
    if args.group == "bench-dut":
        from tools.stage3 import bench_dut     # 延遲載入：只有實機層需要 realhw

        return bench_dut.main(args.action, cli=args.cli, endpoint=args.endpoint, boards=args.boards)
    if args.action == "bundle-plan":
        plan = retirement.bundle_plan(args.stage, retirement.load_retirement(args.metadata), dev=args.dev)
        print(_compact(plan))
        return EXIT_OK
    retirement.write_pre_rc_context(
        args.bundle, args.out, platform=args.platform, run_id=args.run_id, rc_tag=args.rc_tag,
    )
    return EXIT_OK


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as stop:
        # argparse 以 SystemExit 結束（--help 為 0，參數錯誤為 2）；轉成回傳碼，讓行程內呼叫端也能判定。
        return stop.code if isinstance(stop.code, int) else EXIT_INPUT
    if args.group == "ab-run":
        return _ab_run(args)
    try:
        return _run(args)
    except HarnessError as failure:
        code, detail = failure.code, failure.detail
        print(f"{code}: {detail}" if detail else code, file=sys.stderr)
        return EXIT_INPUT
    except Exception as failure:  # noqa: BLE001 - CLI 邊界：只輸出型別名稱，不輸出例外字串
        print(f"internal failure: {exception_label(failure)}", file=sys.stderr)
        return EXIT_FAILURE


if __name__ == "__main__":
    sys.exit(main())
