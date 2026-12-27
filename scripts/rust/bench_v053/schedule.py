"""交錯排程與原始輪次收集（純邏輯；實際跑 worker 的 runner 由呼叫端注入，可用替身測試）。"""
from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import Any, Callable, Sequence

from .judge import RoundSample

BASE = "base"
CAND = "cand"


def round_order(round_idx: int) -> tuple[str, str]:
    """ABBA 交錯：第 0 輪 基準→候選，第 1 輪 候選→基準，依此類推，抵銷時間漂移。"""
    return (BASE, CAND) if round_idx % 2 == 0 else (CAND, BASE)


@dataclass
class RunResult:
    """一次 worker 執行的回報。values 以指標 id 為鍵；errors 非空代表該次執行不可信。"""
    values: dict[str, float | None] = field(default_factory=dict)
    errors: list[str] = field(default_factory=list)
    load: list[float] = field(default_factory=list)
    procs: float | None = None
    extras: dict[str, Any] = field(default_factory=dict)


Runner = Callable[[str, str, str, int, bool], RunResult]  # (side, variant, scenario, round_idx, warmup)


def wait_for_quiet(limit: float, max_wait_s: float, *, load_fn: Callable[[], float | None],
                   sleep_fn: Callable[[float], None] = time.sleep, now_fn: Callable[[], float] = time.monotonic,
                   poll_s: float = 5.0) -> tuple[bool, float | None]:
    """等 1 分鐘 load 降到 limit 以下，最多等 max_wait_s 秒；等不到就照實回報 False（不放寬）。"""
    deadline = now_fn() + max_wait_s
    cur = load_fn()
    while cur is not None and cur > limit and now_fn() < deadline:
        sleep_fn(min(poll_s, max(0.0, deadline - now_fn())))
        cur = load_fn()
    return (cur is not None and cur <= limit), cur


def collect(scenario: str, metric_ids: Sequence[str], variant: str, rounds: int, runner: Runner, *,
            load_fn: Callable[[], float | None], warmup: bool = True,
            before_round: Callable[[], None] | None = None) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """對一個 scenario×variant 做「暖機 → 逐輪交錯」收集；回傳 (原始 metrics 條目, 紀錄)。

    - 暖機各跑一次（基準、候選），結果丟棄；暖機失敗只記錄，不使輪次失效。
    - 每個 worker 例外被攔下並轉為該輪錯誤：缺一輪不得被悄悄略過。
    - 每輪前後各讀一次主機 load，併入該輪的 load 紀錄。
    """
    log: dict[str, Any] = {"scenario": scenario, "variant": variant, "order": [], "warmup_errors": [], "run_errors": [],
                           "samples": []}
    if warmup:
        for side in (BASE, CAND):
            try:
                res = runner(side, variant, scenario, -1, True)
                log["warmup_errors"] += [f"{side}:{e}" for e in res.errors]
            except Exception as e:  # noqa: BLE001 - 暖機失敗只記錄
                log["warmup_errors"].append(f"{side}:{e!r}")
    samples: dict[str, dict[str, list[RoundSample]]] = {m: {BASE: [], CAND: []} for m in metric_ids}
    for r in range(rounds):
        for side in round_order(r):
            log["order"].append(f"{r}:{side}")
            if before_round:
                before_round()
            l0 = load_fn()
            try:
                res = runner(side, variant, scenario, r, False)
                err: list[str] = list(res.errors)
            except Exception as e:  # noqa: BLE001
                res, err = RunResult(), [f"worker 例外：{e!r}"]
            l1 = load_fn()
            if err:
                log["run_errors"].append(f"{r}:{side}:{'；'.join(err)}")
            log.setdefault("run_details", []).append({"round": r, "side": side, "extras": res.extras})
            loads = tuple(x for x in (l0, *res.load, l1) if x is not None)
            log["samples"].append({"round": r, "side": side, "extras": res.extras,
                                   "load": list(loads), "errors": list(err)})
            for m in metric_ids:
                val = res.values.get(m)
                why = (res.extras.get("unreported") or {}).get(m) or "worker 未回報此指標"
                e = "；".join(err) if err else (None if val is not None else why)
                samples[m][side].append(RoundSample(value=None if err else val, load=loads, procs=res.procs, error=e))
            unknown = sorted(set(res.values) - set(metric_ids))
            if unknown:
                log["run_errors"].append(f"{r}:{side}:回報了未登記的指標 {unknown}")
    entries = [{"id": m, "variant": variant,
                "base": [s.to_dict() for s in samples[m][BASE]], "cand": [s.to_dict() for s in samples[m][CAND]]}
               for m in metric_ids]
    return entries, log


def read_loadavg() -> float | None:
    """主機 1 分鐘 load；讀不到回 None（呼叫端必須把「沒有紀錄」當成證據不足，不可當成安靜）。"""
    try:
        with open("/proc/loadavg", encoding="ascii") as f:
            return float(f.read().split()[0])
    except (OSError, ValueError, IndexError):
        return None
