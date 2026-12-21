"""`python3 -m tools.stage3` 命令列入口（T16-a2：只提供 `retirement` 的兩個子命令）。

用法::

    python3 -m tools.stage3 retirement bundle-plan --stage <s> [--dev] [--metadata <檔>]
    python3 -m tools.stage3 retirement pre-rc-context --bundle <B 版本根> --platform linux|windows \\
        --run-id <id> --rc-tag <v1.0.0-rc.N> --out <檔>

- ``bundle-plan``：依 plan 的 bundle_plan 規則表，向 stdout 輸出緊湊 JSON（``ensure_ascii=False``、``sort_keys=True``）；
- ``pre-rc-context``：依 Stage 3 B 寫出預發佈 run-context 檔。這份檔不寫入證據索引，**不得作為出口證據**。

結束碼：0 成功；2 輸入不合法或前置條件不成立（metadata 不可用、規則表拒絕、B 不是退役形狀、``SHA256SUMS`` 與實際檔案
不符、``run_id`` 等欄位格式不合）；1 其他失敗（寫檔失敗、內部錯誤）。stderr 只含受控文字，不含例外字串或絕對路徑。
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Sequence

from tools.stage3 import retirement
from tools.stage3.reason_codes import HarnessError
from tools.stage3.safe_text import exception_label

EXIT_OK = 0
EXIT_FAILURE = 1
EXIT_INPUT = 2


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
    return parser


def _compact(document: object) -> str:
    return json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _run(args: argparse.Namespace) -> int:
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
