"""量測台命令列：`python3 -m scripts.rust.bench_v053 <子命令>`。

量測子命令：size／idle／rpc／command／rx／wal／startup／mgmt／memory／mixed／all；另有 report、size-gate。
所有判定都由 judge.rejudge 從原始輪次重算，這裡只負責組裝參數、核對雜湊、排程與輸出。
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import sys
import tempfile
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable

from . import identity, judge, report, schedule, size_gate, sizing
from .judge import RoundSample

REPO_ROOT = Path(__file__).resolve().parents[3]
MEASURE_SUBS = ("size", "idle", "rpc", "command", "rx", "wal", "startup", "mgmt", "memory", "mixed")
RC_OK, RC_ERROR, RC_USAGE, RC_HASH = 0, 1, 2, 3

PARAMS_FULL: dict[str, Any] = {
    "idle_duration": 60, "idle_warmup": 15, "rpc_samples": 1000, "list_samples": 100, "status_samples": 6,
    "status_interval": 5.0, "cli_samples": 20, "cmd_samples": 100, "cmd16k_n": 30, "echo_samples": 200,
    "rx_seconds": 30, "rx_full_mb": 20, "rx_bigout_mb": 4, "wal_mib": 63, "wal_samples": 15, "startup_reps": 5,
    "mgmt_reps": 4, "memory_cmds": 1000, "capture_n": 5, "capture_mb": 10, "restart_flood_mb": 25,
    "mixed_duration": 300, "settle_s": 5,
}
PARAMS_QUICK: dict[str, Any] = {
    "idle_duration": 10, "idle_warmup": 5, "rpc_samples": 200, "list_samples": 30, "status_samples": 2,
    "status_interval": 5.0, "cli_samples": 5, "cmd_samples": 20, "cmd16k_n": 6, "echo_samples": 40,
    "rx_seconds": 5, "rx_full_mb": 2, "rx_bigout_mb": 1, "wal_mib": 8, "wal_samples": 5, "startup_reps": 2,
    "mgmt_reps": 1, "memory_cmds": 50, "capture_n": 2, "capture_mb": 2, "restart_flood_mb": 4,
    "mixed_duration": 30, "settle_s": 2,
}
LONG_IDLE_S = 1500
DEFAULT_ROUNDS = 4  # 兩組 ABBA：每側各先跑 2 次。實測同一對裡後跑的一側較慢，奇數輪會讓倍數偏離 1.0


_UNSET: Any = object()


@dataclass
class Deps:
    """可替換的外部依賴：測試以替身注入，正式執行用預設值。"""
    runner: schedule.Runner | None = None
    load_fn: Callable[[], float | None] = schedule.read_loadavg
    stripper: Callable[[Path], int] | None = _UNSET  # None＝不量剝符號後大小
    sleep_fn: Callable[[float], None] = time.sleep
    pidns_ok: Callable[[], bool] | None = None
    metrics_trusted: bool = False  # 只給測試：把 --metrics 的自訂表視為版本庫內那份


def _split_pairs(items: list[str] | None) -> dict[str, str]:
    return identity.parse_expect(items)


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="bench_v053", description="serialwrap 0.5.3 量測台")
    sub = ap.add_subparsers(dest="cmd", required=True)

    def common(p: argparse.ArgumentParser) -> None:
        p.add_argument("--base-bin", required=True, help="基準執行檔目錄（含 serialwrapd、serialwrap）")
        p.add_argument("--cand-bin", required=True, help="候選執行檔目錄")
        p.add_argument("--base-label", default="0.5.2", help="內建基準雜湊名稱（預設 0.5.2）")
        p.add_argument("--base-sha256", action="append", metavar="NAME=HEX", help="覆寫基準期望雜湊（可重複）")
        p.add_argument("--cand-sha256", action="append", metavar="NAME=HEX", help="候選期望雜湊（可重複；給了就核對）")
        p.add_argument("--out", help="輸出目錄（預設 /tmp 底下新建；不得放進版本庫）")
        p.add_argument("--stem", help="輸出檔名主幹")
        p.add_argument("--rounds", type=int, default=DEFAULT_ROUNDS,
                       help=f"輪數（預設 {DEFAULT_ROUNDS}＝兩組 ABBA，先後次序對稱；少於 3 輪一律證據不足；奇數輪次序無法完全對稱，報告會標註）")
        p.add_argument("--quick", action="store_true", help="最短設定（只確認可用，通常達不到判定條件）")
        p.add_argument("--long", action="store_true", help="idle 改為 25 分鐘連續量（閒置列要有這份資料才能判定）")
        p.add_argument("--only", metavar="SCENARIO[,SCENARIO]",
                       help="只量這些 scenario（例如 idle_s8）；其餘列照實標「本次未量測」＝證據不足")
        p.add_argument("--pidns", choices=("both", "host", "only"), default="both",
                       help="閒置與掃描類是否另在空 PID namespace 量一次（預設 both）")
        p.add_argument("--load-limit", type=float, help="只允許用於校準（基準與候選 SHA-256 相同）")
        p.add_argument("--min-rounds", type=int, help="只允許用於校準")
        p.add_argument("--wait-quiet", type=float, default=0.0, metavar="SEC",
                       help="每輪前最多等 SEC 秒讓 load 降到上限以下；等不到照實量測（會判 INVALID）")
        p.add_argument("--metrics", help="覆寫指標表（開發與測試用）")
        p.add_argument("--keep", action="store_true", help="保留沙箱目錄（除錯用）")
        p.add_argument("--base-bundle", help="size：基準安裝包解開後的目錄")
        p.add_argument("--cand-bundle", help="size：候選安裝包解開後的目錄")
        p.add_argument("--base-archive", help="size：基準已發布的壓縮包（gzip 原包）")
        p.add_argument("--base-win-bin", help="size：基準 Windows 執行檔目錄")
        p.add_argument("--cand-win-bin", help="size：候選 Windows 執行檔目錄")
        p.add_argument("--base-win-bundle", help="size：基準 Windows 安裝包解開後的目錄")
        p.add_argument("--cand-win-bundle", help="size：候選 Windows 安裝包解開後的目錄")
        p.add_argument("--base-win-zip", help="size：基準已發布的 Windows zip")
        p.add_argument("--compress", choices=("none", "gzip", "xz", "both"), default="none",
                       help="size：重壓安裝包以取得同格式倍數（耗時）")

    for name in (*MEASURE_SUBS, "all"):
        common(sub.add_parser(name, help=f"量測 {name}"))

    rp = sub.add_parser("report", help="由原始輪次重算並輸出報告（不採信檔內 verdict）")
    rp.add_argument("files", nargs="+")
    rp.add_argument("--out")
    rp.add_argument("--stem", default="report")
    rp.add_argument("--plan-limits", action="store_true", help="以計畫限值重算（校準資料會因 load 作廢）")
    rp.add_argument("--metrics")

    sg = sub.add_parser("size-gate", help="CI：剝符號後的體積上限檢查")
    sg.add_argument("--bin-dir", required=True)
    sg.add_argument("--config")
    sg.add_argument("--platform", default="linux")

    wk = sub.add_parser("_worker", help=argparse.SUPPRESS)
    for a in ("--scenario", "--bin-dir", "--root", "--result", "--side", "--params", "--bench-root"):
        wk.add_argument(a, required=True)
    return ap


def _fail(msg: str, rc: int, err: Callable[[str], None]) -> int:
    err(msg)
    return rc


def _size_raw(args: argparse.Namespace, specs: dict[str, judge.MetricSpec], stripper: Callable[[Path], int] | None) -> dict[str, Any]:
    ids = [s.id for s in specs.values() if s.subcommand == "size"]

    def side(role: str) -> dict[str, float | None]:
        g = (lambda n: getattr(args, f"{role}_{n}", None))
        p = lambda v: Path(v) if v else None  # noqa: E731
        return sizing.measure_side(sizing.SideSizeArgs(
            role=role, bin_dir=p(getattr(args, f"{role}_bin")), bundle_dir=p(g("bundle")), archive=p(g("archive")),
            win_bin_dir=p(g("win_bin")), win_bundle_dir=p(g("win_bundle")), win_zip=p(g("win_zip")),
            compress=args.compress), stripper)

    sb, sc = side("base"), side("cand")
    entries = []
    for mid in ids:
        pair: dict[str, list[dict[str, Any]]] = {}
        for role, vals in (("base", sb), ("cand", sc)):
            v = vals.get(mid)
            pair[role] = [RoundSample(value=v, error=None if v is not None else "本次未提供此產物").to_dict()]
        entries.append({"id": mid, "variant": judge.VARIANT_HOST, **pair})
    return {"expect": ids, "metrics": entries}


def do_measure(args: argparse.Namespace, deps: Deps, out: Callable[[str], None], err: Callable[[str], None]) -> int:
    specs = judge.load_specs(args.metrics)
    if deps.metrics_trusted:
        specs.canonical = True
    if args.quick and args.long:
        return _fail("--quick 與 --long 不能同時使用", RC_USAGE, err)
    only = [x for x in (args.only or "").split(",") if x]
    unknown = sorted(set(only) - {s.scenario for s in specs.values() if s.scenario})
    if unknown:
        return _fail(f"--only 含未知 scenario：{', '.join(unknown)}", RC_USAGE, err)
    args.base_bin, args.cand_bin = os.path.abspath(args.base_bin), os.path.abspath(args.cand_bin)
    commit_start = identity.commit_info(REPO_ROOT)
    expected_base = identity.pinned(args.base_label)
    try:
        expected_base.update(_split_pairs(args.base_sha256))
        base_info = identity.verify_dir("基準", args.base_bin, expected_base)
        cand_info = identity.verify_dir("候選", args.cand_bin, _split_pairs(args.cand_sha256))
    except identity.HashMismatch as e:
        return _fail(f"拒絕量測：{e}", RC_HASH, err)
    calibration = identity.same_binaries(base_info, cand_info)
    try:
        limits = judge.resolve_limits(load_max=args.load_limit, rounds=args.min_rounds, calibration=calibration)
    except ValueError as e:
        return _fail(str(e), RC_USAGE, err)
    if args.rounds < 1:
        return _fail("--rounds 至少為 1", RC_USAGE, err)

    subs = list(MEASURE_SUBS) if args.cmd == "all" else [args.cmd]
    params = dict(PARAMS_QUICK if args.quick else PARAMS_FULL)
    if args.long:
        params["idle_duration"] = LONG_IDLE_S
    outdir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="sw.bench-out."))
    outdir.mkdir(parents=True, exist_ok=True)
    stem = args.stem or f"{args.cmd}-{time.strftime('%Y%m%dT%H%M%S')}"

    variants_wanted = {"both": [judge.VARIANT_HOST, judge.VARIANT_PIDNS], "host": [judge.VARIANT_HOST],
                       "only": [judge.VARIANT_PIDNS]}[args.pidns]
    pidns_ok = True
    needs_pidns = judge.VARIANT_PIDNS in variants_wanted and any(
        spec.pidns for spec in specs.values() if spec.subcommand in subs and spec.subcommand != "size")
    if needs_pidns:
        pidns_ok = deps.pidns_ok() if deps.pidns_ok else _default_pidns_ok()
    bench_root: Path | None = None
    runner = deps.runner
    runner_ctx = None
    if runner is None and any(s != "size" for s in subs):
        from . import runner as runner_mod  # POSIX 專屬，延遲載入

        bench_root = Path(tempfile.mkdtemp(prefix="sw.bench."))
        runner_ctx = runner_mod.WorkerRunner(args.base_bin, args.cand_bin, params, bench_root, keep=args.keep)
        runner = runner_ctx

    raw: dict[str, Any] = {"expect": [], "metrics": [], "variants": [], "calibration": calibration,
                           "limits": asdict(limits), "limits_overridden": judge.is_relaxed(limits),
                           "metrics_sha256": specs.sha256, "metrics_canonical": specs.canonical}
    logs: list[dict[str, Any]] = []
    try:
        for sub in subs:
            if sub == "size":
                part = _size_raw(args, specs, _default_stripper() if deps.stripper is _UNSET else deps.stripper)
                raw["expect"] += part["expect"]
                raw["metrics"] += part["metrics"]
                _add_variant(raw, judge.VARIANT_HOST)
                continue
            assert runner is not None
            profile = (judge.PROFILE_QUICK if args.quick
                       else judge.PROFILE_LONG if (args.long and sub == "idle") else judge.PROFILE_FULL)
            for scenario, ids in judge.scenarios_of(specs, sub).items():
                raw["expect"] += ids
                if only and scenario not in only:
                    continue
                for variant in variants_wanted:
                    ids_v = [i for i in ids if variant == judge.VARIANT_HOST or specs[i].pidns]
                    if variant == judge.VARIANT_PIDNS and not ids_v:
                        continue
                    _add_variant(raw, variant)
                    if variant == judge.VARIANT_PIDNS and not pidns_ok:
                        continue  # 做不到就不產生資料：該列在重算時判證據不足
                    quiet = None
                    if args.wait_quiet > 0:
                        quiet = lambda: schedule.wait_for_quiet(limits.load_max, args.wait_quiet,  # noqa: E731
                                                                load_fn=deps.load_fn, sleep_fn=deps.sleep_fn)
                    entries, log = schedule.collect(scenario, ids_v, variant, args.rounds, runner,
                                                    load_fn=deps.load_fn, before_round=quiet,
                                                    warmup=profile != judge.PROFILE_LONG)  # 25 分鐘不再多做整輪暖機
                    for e in entries:
                        e["profile"] = profile
                    raw["metrics"] += entries
                    logs.append(log)
        raw["expect"] = list(dict.fromkeys(raw["expect"]))
        recheck = ([f"base:{n}" for n in identity.recheck(base_info)]
                   + [f"cand:{n}" for n in identity.recheck(cand_info)])
        if recheck:
            raw["void_reason"] = f"量測期間受測執行檔被改動（{', '.join(recheck)}），整次結果作廢"
        if runner_ctx is not None and runner_ctx.leftovers:
            raw["void_reason"] = f"結束後仍有殘留行程 {sorted(set(runner_ctx.leftovers))}，整次結果作廢"
    finally:
        if bench_root is not None and not args.keep:
            shutil.rmtree(bench_root, ignore_errors=True)

    commit_end = identity.commit_info(REPO_ROOT)
    raw["meta"] = {
        "host": identity.host_info(), "order_balanced": args.rounds % 2 == 0,
        "commit": commit_start, "commit_end": commit_end,
        "commit_changed": commit_start != commit_end, "subcommands": subs, "only": only,
        "artifacts": {"base": base_info, "cand": cand_info}, "params": params, "rounds": args.rounds,
        "pidns_requested": args.pidns, "pidns_available": pidns_ok, "collect_logs": logs,
        "base_label": args.base_label,
    }
    rows = judge.rejudge(raw, specs, limits=limits)
    rep = report.build_report(raw, rows)
    jp, mp = report.write_report(outdir, stem, rep)
    counts: dict[str, int] = {}
    for r in rows:
        counts[r.verdict] = counts.get(r.verdict, 0) + 1
    out(f"JSON：{jp}")
    out(f"Markdown：{mp}")
    out("判定摘要：" + "、".join(f"{k} {v}" for k, v in counts.items()))
    return RC_OK


def _add_variant(raw: dict[str, Any], variant: str) -> None:
    if variant not in raw["variants"]:
        raw["variants"].append(variant)


def _default_pidns_ok() -> bool:
    from . import runner as runner_mod

    return runner_mod.pidns_available()


def _default_stripper() -> Callable[[Path], int] | None:
    cfg = size_gate.load_config()
    cmd = list(cfg["strip_cmd"])
    if shutil.which(cmd[0]) is None:
        return None
    return lambda p: size_gate.strip_copy(Path(p), cmd)


def do_report(args: argparse.Namespace, out: Callable[[str], None], err: Callable[[str], None]) -> int:
    parts = [json.loads(Path(f).read_text(encoding="utf-8")) for f in args.files]
    try:
        raw = report.merge_raw(parts)
    except report.MergeError as e:
        return _fail(str(e), RC_USAGE, err)
    specs = judge.load_specs(args.metrics)
    limits = judge.PLAN_LIMITS if args.plan_limits else None
    rep = report.build_report(raw, judge.rejudge(raw, specs, limits=limits))
    outdir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="sw.bench-out."))
    jp, mp = report.write_report(outdir, args.stem, rep)
    out(f"JSON：{jp}")
    out(f"Markdown：{mp}")
    return RC_OK


def _raise_interrupt(signum: int, _frame: Any) -> None:
    raise KeyboardInterrupt(f"收到訊號 {signum}")


def entry() -> int:
    """命令列入口：把 SIGTERM／SIGHUP 轉成 KeyboardInterrupt，讓 finally 區塊有機會終止 worker 與拋棄式 daemon。

    被中斷的量測不輸出報告（不留下看似完整的半套資料），結束碼 130。
    """
    for name in ("SIGTERM", "SIGHUP"):
        sig = getattr(signal, name, None)
        if sig is not None:
            signal.signal(sig, _raise_interrupt)
    try:
        return main()
    except KeyboardInterrupt as e:
        print(f"量測被中斷（{e}）：已終止 worker 與拋棄式 daemon，未輸出報告", file=sys.stderr)
        return 130


def main(argv: list[str] | None = None, deps: Deps | None = None, *, out: Callable[[str], None] = print,
         err: Callable[[str], None] | None = None) -> int:
    err = err or (lambda m: print(m, file=sys.stderr))
    try:
        args = build_parser().parse_args(argv)
    except SystemExit as e:
        return int(e.code or 0) if isinstance(e.code, int) else RC_USAGE
    if args.cmd == "size-gate":
        return size_gate.run(args.bin_dir, config_path=args.config, platform=args.platform, out=out)
    if args.cmd == "report":
        return do_report(args, out, err)
    if args.cmd == "_worker":
        from . import runner as runner_mod

        return runner_mod.worker_main(args)
    return do_measure(args, deps or Deps(), out, err)
