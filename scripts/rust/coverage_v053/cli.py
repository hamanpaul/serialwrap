"""命令列：judge（95%/90% 目標判定）、gate（CI 棘輪門檻）、suggest（產生豁免條目）、run（建置＋量測，Linux／Windows）、selfcheck。"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from . import exemptions as ex
from .judge import evaluate, render
from .report import write_report
from .rustsrc import DEFAULT_CRATES, scan_tree

DATA_DIR = Path("scripts/rust/coverage_v053/data")


def _common(p: argparse.ArgumentParser) -> None:
    p.add_argument("--root", default=".", help="repo 根目錄（預設目前目錄）")
    p.add_argument("--crate", action="append", dest="crates", help="納入分母的 crate（可重複；預設為 K1 的五個）")
    p.add_argument("--input", action="append", default=[], help="平台輸出目錄（內含 lcov.info 與 meta.json；可重複）")
    p.add_argument("--exemptions", help="豁免登記檔（預設 <root>/%s/exemptions.json，不存在則視為沒有豁免）" % DATA_DIR)
    p.add_argument("--allow-dirty", action="store_true", help="容許量測時工作樹不乾淨（僅開發用；CI 不得使用）")
    p.add_argument("--report-dir", help="寫出 report.json／lines.tsv／report.md／k5-uncovered.{json,md}")
    p.add_argument("--base-ref", help="PR 模式（K3）：與此 base 參照比對，改動的可執行行未覆蓋又沒有登記理由即失敗；不給則不檢查 K3")
    p.add_argument("--head-ref", default=None, help="PR 模式（K3）受測 commit 參照（須搭配 --base-ref，預設 HEAD；離線判定歷史資料可指定該次受測 SHA）")


def _default(root: Path, given: str | None, name: str) -> Path | None:
    if given:
        return Path(given)
    p = root / DATA_DIR / name
    return p if p.is_file() else None


def _judge_like(args: argparse.Namespace, mode: str) -> int:
    root = Path(args.root)
    crates = tuple(args.crates) if args.crates else DEFAULT_CRATES
    v = evaluate(
        root,
        [Path(x) for x in args.input],
        mode=mode,
        crates=crates,
        exemptions_path=_default(root, args.exemptions, "exemptions.json"),
        thresholds_path=_default(root, getattr(args, "thresholds", None), "thresholds.json") if mode == "gate" else None,
        base_thresholds_path=Path(args.base_thresholds) if getattr(args, "base_thresholds", None) else None,
        allow_dirty=args.allow_dirty,
        allow_missing=tuple(getattr(args, "allow_missing", None) or ()),
        base_ref=args.base_ref,
        head_ref=args.head_ref,
    )
    sys.stdout.write(render(v))
    if args.report_dir:
        for p in write_report(v, Path(args.report_dir)):
            print(f"報告：{p}")
    return v.exit_code


def _suggest(args: argparse.Namespace) -> int:
    root = Path(args.root)
    crates = tuple(args.crates) if args.crates else DEFAULT_CRATES
    scan = scan_tree(root, crates)
    out = []
    for spec in args.targets:
        rel, _, ln = spec.rpartition(":")
        if not rel or not ln.isdigit() or rel not in scan.files:
            print(f"無法解析 {spec}（格式：crates/<c>/src/<檔>.rs:<行>）", file=sys.stderr)
            return 2
        why = scan.exclusion(rel, int(ln))
        if why:
            print(f"{spec} 是被結構扣除的測試碼（{why}），不需要豁免", file=sys.stderr)
            return 2
        out.append(ex.suggest_entry(scan, rel, int(ln), category=args.category, reason=args.reason))
    print(json.dumps(out, ensure_ascii=False, indent=1))
    return 0


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="python3 -m scripts.rust.coverage_v053", description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    j = sub.add_parser("judge", help="95%%/90%% 目標判定（K1、K2）：退出碼 0 達標（合併 ≥95%% 且每個 crate ≥90%%）/1 未達/3 證據不足")
    _common(j)
    g = sub.add_parser("gate", help="CI 棘輪門檻（K4）：退出碼 0 通過／1 失敗／3 證據不足；通過不代表已達 95%%/90%% 目標")
    _common(g)
    g.add_argument("--thresholds", help="已登記的未覆蓋數（預設 <root>/%s/thresholds.json）" % DATA_DIR)
    g.add_argument("--base-thresholds", help="base 分支上的門檻檔；本檔任何數字比它大即失敗（只能往下調）")
    g.add_argument("--allow-missing", action="append", choices=["windows", "linux"], help="該平台沒有資料時改以其他平台做暫時門檻（仍印出「未量」，不當總數）")
    s = sub.add_parser("suggest", help="為指定行產生可貼進豁免登記檔的條目")
    s.add_argument("--root", default=".")
    s.add_argument("--crate", action="append", dest="crates")
    s.add_argument("--category", required=True, choices=list(ex.CATEGORIES))
    s.add_argument("--reason", required=True)
    s.add_argument("targets", nargs="+", help="crates/<c>/src/<檔>.rs:<行>")
    r = sub.add_parser("run", help="建置＋執行測試＋合併＋輸出本平台的 lcov.info 與 meta.json")
    from . import runner

    runner.add_run_arguments(r)
    ms = sub.add_parser("merge-shards", help="合併同一平台多批 shard 的 lcov.info 與 meta.json，並核對涵蓋完整")
    runner.add_merge_shards_arguments(ms)
    c = sub.add_parser("selfcheck", help="證明被 abort 的子行程計數仍會留在計數檔內（K6）")
    c.add_argument("--workdir", help="暫存目錄（預設 TMPDIR 下新建）")
    return ap


def _utf8_console() -> None:
    """輸出一律 UTF-8：hosted Windows 的 stdout 預設 cp1252，第一句中文就會讓量測中途崩潰。"""
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")


def main(argv: list[str] | None = None) -> int:
    _utf8_console()
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.cmd in ("judge", "gate"):
        if args.base_ref is not None and not args.base_ref.strip():
            parser.error("--base-ref 不得為空")
        if args.head_ref is not None:
            if not args.head_ref.strip():
                parser.error("--head-ref 不得為空")
            if not args.base_ref:
                parser.error("--head-ref 只能搭配 --base-ref（PR 模式 K3）使用")
    if args.cmd == "judge":
        return _judge_like(args, "judge")
    if args.cmd == "gate":
        return _judge_like(args, "gate")
    if args.cmd == "suggest":
        return _suggest(args)
    from . import runner

    if args.cmd == "run":
        return runner.cmd_run(args)
    if args.cmd == "merge-shards":
        return runner.cmd_merge_shards(args)
    return runner.cmd_selfcheck(args)
