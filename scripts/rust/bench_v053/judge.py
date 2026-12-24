"""0.5.3 量測台的判定邏輯（純函式；只用 stdlib，不 import 任何 POSIX 專屬模組）。

規則依據：0.5.3 裁決「數字的誠實規則」與合併計畫第 2 節共同規則：

- 基準為 0.5.2 release，與候選同機交錯量測，至少 3 輪取中位數。
- load ≤4、基準各輪差距 ≤10%、行程數差 ≤10%，否則該次作廢（INVALID），**不得輸出倍數**。
- 每列固定列出「擁有者目標」與「本版門檻」；未達 10／100 倍者不得標示「達標」。
- 缺一輪、量到 0、缺 load／行程數紀錄一律判「證據不足」。

此模組是唯一的判定來源：量測執行期只負責產生原始輪次資料，`report` 也從原始輪次重算判定，
不採信檔案裡既有的 verdict 字串。
"""
from __future__ import annotations

import hashlib
import json
import math
import statistics
from decimal import ROUND_DOWN, Decimal
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Mapping, Sequence

from .params import LONG_IDLE_S, PARAMS_FULL

HERE = Path(__file__).resolve().parent
METRICS_PATH = HERE / "metrics.json"

VERDICT_ACHIEVED = "達標"
VERDICT_RELEASE = "只過本版門檻"
VERDICT_MISSED = "未達"
VERDICT_INSUFFICIENT = "證據不足"
VERDICT_INVALID = "INVALID"
VERDICT_CALIBRATION = "校準"
VERDICTS = (VERDICT_ACHIEVED, VERDICT_RELEASE, VERDICT_MISSED, VERDICT_INSUFFICIENT,
            VERDICT_INVALID, VERDICT_CALIBRATION)

STATUS_VALID = "VALID"
STATUS_INVALID = "INVALID"
STATUS_INSUFFICIENT = "INSUFFICIENT"

VARIANT_HOST = "host"
VARIANT_PIDNS = "pidns"


# ---------------------------------------------------------------- 統計

def median(values: Sequence[float]) -> float:
    if not values:
        raise ValueError("median：空序列")
    return float(statistics.median(values))


def percentile(values: Sequence[float], p: float) -> float:
    """最近秩（nearest-rank）百分位；p 為 0～1。"""
    if not values:
        raise ValueError("percentile：空序列")
    if not 0.0 <= p <= 1.0:
        raise ValueError("percentile：p 須在 0～1")
    ordered = sorted(values)
    idx = max(0, min(len(ordered) - 1, math.ceil(p * len(ordered)) - 1))
    return float(ordered[idx])


def spread(values: Sequence[float]) -> float:
    """相對差距 (max−min)／median；中位數為 0 時，全相等回 0，否則回 inf。"""
    if not values:
        raise ValueError("spread：空序列")
    lo, hi, med = min(values), max(values), median(values)
    if hi == lo:
        return 0.0
    if med == 0:
        return math.inf
    return (hi - lo) / abs(med)


# ---------------------------------------------------------------- 限值與規格

_LIMIT_FLOATS = ("load_max", "baseline_spread_max", "proc_diff_max", "calibration_tol")


@dataclass(frozen=True)
class Limits:
    """判定限值。建構時就拒絕 NaN／無限／負值：NaN 與任何數值比較都為 false，會讓對應的閘門悄悄失效。"""
    load_max: float = 4.0
    baseline_spread_max: float = 0.10
    proc_diff_max: float = 0.10
    min_rounds: int = 3
    calibration_tol: float = 0.10

    def __post_init__(self) -> None:
        for name in _LIMIT_FLOATS:
            v = getattr(self, name)
            if isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v) or v < 0:
                raise ValueError(f"限值 {name} 必須是有限且不小於 0 的數字，收到 {v!r}")
        if isinstance(self.min_rounds, bool) or not isinstance(self.min_rounds, int) or self.min_rounds < 1:
            raise ValueError(f"限值 min_rounds 必須是不小於 1 的整數，收到 {self.min_rounds!r}")

    @classmethod
    def from_raw(cls, data: Any) -> "Limits":
        """由原始檔的 limits 欄位重建。欄位缺漏沿用預設；任何欄位不可用（NaN、無限、型別錯誤）就整組回到計畫限值，
        不採信壞資料，也不讓壞資料關掉閘門。"""
        if not isinstance(data, dict):
            return PLAN_LIMITS
        kw: dict[str, Any] = {}
        try:
            for name in (*_LIMIT_FLOATS, "min_rounds"):
                if name not in data:
                    continue
                v = data[name]
                if isinstance(v, bool) or v is None:
                    raise ValueError(f"{name} 型別無效")
                if name == "min_rounds":
                    v = int(v) if isinstance(v, str) or (isinstance(v, float) and v.is_integer()) else v
                else:
                    v = float(v)
                kw[name] = v
            return cls(**kw)
        except (TypeError, ValueError):
            return PLAN_LIMITS


PLAN_LIMITS = Limits()


def is_relaxed(limits: Limits) -> bool:
    """任一限值比計畫寬鬆（更嚴格不算放寬）。"""
    return (limits.load_max > PLAN_LIMITS.load_max
            or limits.baseline_spread_max > PLAN_LIMITS.baseline_spread_max
            or limits.proc_diff_max > PLAN_LIMITS.proc_diff_max
            or limits.min_rounds < PLAN_LIMITS.min_rounds)


def resolve_limits(*, load_max: float | None = None, rounds: int | None = None,
                   calibration: bool = False) -> Limits:
    """由參數組出限值。放寬只允許在校準（基準與候選為同一個檔案）時，其餘一律拒絕。"""
    limits = Limits(load_max=PLAN_LIMITS.load_max if load_max is None else float(load_max),
                    min_rounds=PLAN_LIMITS.min_rounds if rounds is None else int(rounds))
    if is_relaxed(limits) and not calibration:
        raise ValueError("放寬限值只允許用於校準（基準與候選的 SHA-256 相同）；產品判定必須使用計畫限值")
    return limits


@dataclass(frozen=True)
class Threshold:
    kind: str  # abs_max｜rel_max｜publish
    value: float | None
    text: str


@dataclass(frozen=True)
class MetricSpec:
    id: str
    title: str
    unit: str
    subcommand: str
    owner_target: float | None
    threshold: Threshold
    ref_base: float | None = None
    deterministic: bool = False
    pidns: bool = False
    note: str | None = None
    scenario: str = ""
    cross_format: bool = False  # 基準與候選本來就是不同格式（例如 gzip 對 xz）：校準時不檢查 1.0 偏差


class SpecTable(dict):
    """指標表（id → MetricSpec）。canonical＝內容與版本庫內的 metrics.json 逐位元組相同。

    `--metrics` 換成別份表（調低擁有者目標、放寬門檻）就能讓同一份資料變成「達標」，所以非 canonical 的表
    只允許校準使用，產品判定一律證據不足。
    """

    canonical: bool = True
    sha256: str = ""


def _file_sha256(path: Path | str) -> str:
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def load_specs(path: Path | str | None = None) -> SpecTable:
    raw_bytes = Path(path or METRICS_PATH).read_bytes()
    data = json.loads(raw_bytes.decode("utf-8"))
    specs = SpecTable()
    specs.sha256 = hashlib.sha256(raw_bytes).hexdigest()
    specs.canonical = specs.sha256 == _file_sha256(METRICS_PATH)
    for m in data["metrics"]:
        thr = m["threshold"]
        spec = MetricSpec(
            id=m["id"], title=m["title"], unit=m["unit"], subcommand=m["subcommand"],
            owner_target=m.get("owner_target"),
            threshold=Threshold(thr["kind"], thr.get("value"), thr["text"]),
            ref_base=m.get("ref_base"), deterministic=bool(m.get("deterministic")),
            pidns=bool(m.get("pidns")), note=m.get("note"), scenario=m.get("scenario", ""),
            cross_format=bool(m.get("cross_format")))
        if spec.id in specs:
            raise ValueError(f"指標重複：{spec.id}")
        if spec.threshold.kind not in ("abs_max", "rel_max", "publish"):
            raise ValueError(f"{spec.id}：未知門檻種類 {spec.threshold.kind}")
        if spec.threshold.kind != "publish" and spec.threshold.value is None:
            raise ValueError(f"{spec.id}：門檻缺數值")
        specs[spec.id] = spec
    return specs


def scenarios_of(specs: dict[str, MetricSpec], subcommand: str) -> dict[str, list[str]]:
    """子命令 → {scenario: [指標 id]}（依 metrics.json 順序）。"""
    out: dict[str, list[str]] = {}
    for spec in specs.values():
        if spec.subcommand == subcommand:
            out.setdefault(spec.scenario, []).append(spec.id)
    return out


# ---------------------------------------------------------------- 輪次資料與列

@dataclass
class RoundSample:
    value: float | None
    load: tuple[float, ...] = ()
    procs: float | None = None
    error: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {"value": self.value, "load": list(self.load), "procs": self.procs, "error": self.error}

    @classmethod
    def from_dict(cls, d: dict[str, Any]) -> "RoundSample":
        return cls(value=d.get("value"), load=tuple(float(x) for x in d.get("load") or ()),
                   procs=d.get("procs"), error=d.get("error"))


def _valid_value(v: Any) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) and v >= 0


@dataclass
class Row:
    id: str
    variant: str
    title: str
    unit: str
    subcommand: str
    owner_target: float | None
    threshold_text: str
    threshold_kind: str
    threshold_value: float | None
    ref_base: float | None
    verdict: str
    status: str
    reasons: list[str] = field(default_factory=list)
    base: float | None = None
    cand: float | None = None
    ratio: float | None = None
    diagnostic_ratio: float | None = None
    rounds_base: int = 0
    rounds_cand: int = 0
    base_values: list[float | None] = field(default_factory=list)
    cand_values: list[float | None] = field(default_factory=list)
    baseline_spread: float | None = None
    load_max_seen: float | None = None
    proc_diff: float | None = None
    calibration: dict[str, Any] | None = None
    note: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return dict(self.__dict__)


def _row(spec: MetricSpec, variant: str, verdict: str, status: str, reasons: list[str],
         bs: Sequence[RoundSample], cs: Sequence[RoundSample], **kw: Any) -> Row:
    return Row(id=spec.id, variant=variant, title=spec.title, unit=spec.unit, subcommand=spec.subcommand,
               owner_target=spec.owner_target, threshold_text=spec.threshold.text,
               threshold_kind=spec.threshold.kind, threshold_value=spec.threshold.value,
               ref_base=spec.ref_base, verdict=verdict, status=status, reasons=reasons,
               rounds_base=len(bs), rounds_cand=len(cs),
               base_values=[s.value for s in bs], cand_values=[s.value for s in cs],
               note=spec.note, **kw)


PROFILE_QUICK, PROFILE_FULL, PROFILE_LONG = "quick", "full", "long"
PROFILES = (PROFILE_QUICK, PROFILE_FULL, PROFILE_LONG)


def profile_block(spec: MetricSpec, profile: str | None, params: Mapping[str, Any] | None = None) -> str | None:
    """量測設定檔不足以支持產品判定時回傳原因，否則 None。

    - quick：資料量被縮小（例如 8 MiB 的 WAL 套在 64 MiB 的列上），不得判任何產品判定。
    - 閒置列：計畫要求閒置要有一次連續量 25 分鐘（idle --long）；60 秒資料只作診斷。
    - profile 缺省（None）：量測台輸出的動態指標一定帶設定檔；沒有就無法證明資料量與閒置時長，不作產品判定
      （舊版原始檔、手寫資料都在此列，需重新量測）。決定性量測（大小）不適用。
    """
    if spec.deterministic:
        return None
    if profile is None:
        return "原始資料沒有量測設定檔（profile）紀錄，無法證明資料量與閒置時長，不作產品判定；請用目前的量測台重新量測"
    if profile not in PROFILES:
        return f"未知的量測設定 {profile!r}，不作產品判定"
    if profile == PROFILE_QUICK:
        return "最短設定（--quick）只確認可用，資料量不足以支持產品判定"
    if spec.subcommand == "idle" and profile != PROFILE_LONG:
        return "計畫要求閒置要有一次連續量 25 分鐘（idle --long）；60 秒資料只作診斷，不作產品判定"
    return params_block(spec, profile, params)


def params_block(spec: MetricSpec, profile: str, params: Mapping[str, Any] | None) -> str | None:
    """profile 只是字串：必須與這筆資料實際使用的參數相符，否則不作產品判定。

    - 每個參數都不得小於完整設定（資料量、樣本數、時長）；缺參數、非數值、NaN、負值一律不合格。
    - 標 long 的閒置列，閒置時長必須達 25 分鐘。
    """
    if not isinstance(params, Mapping):
        return "原始資料沒有量測參數紀錄，無法核對 profile 與實際資料量，不作產品判定；請用目前的量測台重新量測"
    for key, need in PARAMS_FULL.items():
        v = params.get(key)
        if not _valid_value(v):
            return f"量測參數 {key} 缺漏或無效（{v!r}），無法核對 profile，不作產品判定"
        if v < need:
            return f"量測參數 {key}={v:g} 小於完整設定的 {need:g}，資料量不足以支持產品判定（profile 與實際參數不符）"
    if spec.subcommand == "idle" and profile == PROFILE_LONG and params["idle_duration"] < LONG_IDLE_S:
        return (f"profile 標 long，但 idle_duration={params['idle_duration']:g} 秒不足 {LONG_IDLE_S} 秒（25 分鐘），"
                "不作產品判定")
    return None


def judge_metric(spec: MetricSpec, base: Sequence[RoundSample], cand: Sequence[RoundSample], *,
                 limits: Limits = PLAN_LIMITS, calibration: bool = False,
                 variant: str = VARIANT_HOST, profile: str | None = None,
                 params: Mapping[str, Any] | None = None) -> Row:
    """判定單一指標。判定順序：證據不足（缺輪／錯誤／缺紀錄）→ 作廢 → 量到 0 → 放寬限值 → 校準 → 門檻階梯。"""
    need = 1 if spec.deterministic else limits.min_rounds

    # 1. 缺輪、輪次錯誤：證據不足（不剔除壞輪次，避免挑選資料）
    missing: list[str] = []
    for label, samples in (("基準", base), ("候選", cand)):
        bad = [i + 1 for i, s in enumerate(samples) if s.error is not None or not _valid_value(s.value)]
        if len(samples) < need:
            missing.append(f"{label}只有 {len(samples)} 輪，至少需要 {need} 輪")
        if bad:
            errs = "；".join(str(samples[i - 1].error or "數值無效") for i in bad)
            missing.append(f"{label}第 {','.join(map(str, bad))} 輪無有效數值（{errs}）")
    if len(base) != len(cand):
        missing.append(f"基準 {len(base)} 輪與候選 {len(cand)} 輪不對稱")
    if missing:
        return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT, missing, base, cand)

    bvals = [float(s.value) for s in base]  # type: ignore[arg-type]
    cvals = [float(s.value) for s in cand]  # type: ignore[arg-type]
    extra: dict[str, Any] = {}

    if spec.deterministic:
        # 決定性量測（檔案大小）：只要求各輪數值相同；load、行程數與差距規則不適用。
        if len(set(bvals)) > 1 or len(set(cvals)) > 1:
            return _row(spec, variant, VERDICT_INVALID, STATUS_INVALID,
                        ["決定性量測各輪數值不一致（檔案在量測期間被改動？）"], base, cand)
    else:
        loads = [x for s in (*base, *cand) for x in s.load]
        if not loads:
            return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                        ["缺 load 紀錄，無法證明量測期間主機安靜"], base, cand)
        if not all(_valid_value(x) for x in loads):  # NaN 與任何門檻比較都為 false：不得當成「安靜」
            return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                        ["load 紀錄含無效數值（NaN、無限或負值），無法證明量測期間主機安靜"], base, cand)
        pb = [s.procs for s in base]
        pc = [s.procs for s in cand]
        if any(p is None for p in (*pb, *pc)):
            return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                        ["缺行程數紀錄，無法比較兩側環境"], base, cand)
        if not all(_valid_value(p) for p in (*pb, *pc)):
            return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                        ["行程數紀錄含無效數值（NaN、無限或負值），無法比較兩側環境"], base, cand)
        invalid: list[str] = []
        extra["load_max_seen"] = max(loads)
        if extra["load_max_seen"] > limits.load_max:
            invalid.append(f"load {extra['load_max_seen']:.2f} 超過上限 {limits.load_max:g}")
        bspread = spread(bvals)
        extra["baseline_spread"] = bspread
        if bspread > limits.baseline_spread_max:
            invalid.append(f"基準各輪差距 {bspread * 100:.1f}% 超過 {limits.baseline_spread_max * 100:g}%")
        mb, mc = median([float(p) for p in pb]), median([float(p) for p in pc])  # type: ignore[arg-type]
        pdiff = abs(mc - mb) / mb if mb > 0 else math.inf
        extra["proc_diff"] = pdiff
        if pdiff > limits.proc_diff_max:
            invalid.append(f"兩側行程數差 {pdiff * 100:.1f}% 超過 {limits.proc_diff_max * 100:g}%")
        if invalid:
            return _row(spec, variant, VERDICT_INVALID, STATUS_INVALID, invalid, base, cand, **extra)

    bm, cm = median(bvals), median(cvals)
    if bm == 0 or cm == 0:
        which = "基準" if bm == 0 else "候選"
        return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                    [f"{which}中位數為 0，疑似量測失敗，不輸出倍數"], base, cand, base=bm, cand=cm, **extra)
    ratio = bm / cm

    if is_relaxed(limits) and not calibration:
        return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                    ["限值被放寬，不得作產品判定"], base, cand, base=bm, cand=cm,
                    diagnostic_ratio=ratio, **extra)

    if calibration:
        cal: dict[str, Any] = {"bias_ok": abs(ratio - 1.0) <= limits.calibration_tol, "tolerance": limits.calibration_tol}
        reasons = ["基準與候選為同一個檔案：只檢查量測台偏差，不作產品判定"]
        if spec.cross_format:
            cal.update(bias_ok=None, applicable=False)
            reasons.append("跨格式列：基準與候選本來就不同格式，不適用 1.0 偏差檢查（看同格式列）")
        return _row(spec, variant, VERDICT_CALIBRATION, STATUS_VALID,
                    reasons + ([] if not is_relaxed(limits) else ["限值已放寬（僅校準）"]),
                    base, cand, base=bm, cand=cm, ratio=ratio, calibration=cal, **extra)

    why = profile_block(spec, profile, params)
    if why:
        return _row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT, [why], base, cand,
                    base=bm, cand=cm, diagnostic_ratio=ratio, **extra)

    thr = spec.threshold
    if thr.kind == "abs_max":
        thr_ok: bool | None = cm <= float(thr.value)  # type: ignore[arg-type]
    elif thr.kind == "rel_max":
        thr_ok = cm <= float(thr.value) * bm  # type: ignore[arg-type]
    else:
        thr_ok = None
    owner_ok = spec.owner_target is not None and ratio >= float(spec.owner_target)

    reasons: list[str] = []
    if thr_ok is None:  # 僅公布列：沒有本版門檻，只看擁有者目標
        verdict = VERDICT_ACHIEVED if owner_ok else VERDICT_MISSED
    elif not thr_ok:
        verdict = VERDICT_MISSED
        if owner_ok:
            reasons.append("倍數已達擁有者目標，但未滿足本版門檻，仍判未達")
    elif owner_ok:
        verdict = VERDICT_ACHIEVED
    else:
        verdict = VERDICT_RELEASE
    return _row(spec, variant, verdict, STATUS_VALID, reasons, base, cand, base=bm, cand=cm, ratio=ratio, **extra)


# ---------------------------------------------------------------- 由原始輪次重算整份報告

def _samples(entries: Iterable[dict[str, Any]] | None) -> list[RoundSample]:
    return [RoundSample.from_dict(e) for e in entries or ()]


def void_of(data: dict[str, Any]) -> str | None:
    """原始資料（整份或單一指標條目）的作廢原因；沒有回 None。欄位存在但為空字串仍視為作廢。"""
    v = data.get("void_reason")
    if v is None or v is False:
        return None
    return str(v) or "作廢（原因欄位為空）"


def rejudge(raw: dict[str, Any], specs: dict[str, MetricSpec] | None = None, *,
            limits: Limits | None = None) -> list[Row]:
    """依原始輪次資料重算所有列；檔案內任何既有 verdict 都被忽略。

    raw["expect"]：本次預期出現的指標 id；raw["variants"]：要出現的環境（host／pidns）；
    raw["metrics"]：[{id, variant, base:[…], cand:[…]}]。預期卻沒資料的列判證據不足。
    """
    specs = specs or load_specs()
    calibration = bool(raw.get("calibration"))
    lim = limits or Limits.from_raw(raw.get("limits") or {})
    if is_relaxed(lim) and not calibration:
        # 手改限值的原始檔：一律回到計畫限值重算
        lim = PLAN_LIMITS
    data = {(m["id"], m.get("variant", VARIANT_HOST)): m for m in raw.get("metrics", [])}
    void = void_of(raw)
    table_why = None
    if not calibration:
        if not getattr(specs, "canonical", True):
            table_why = "指標表不是版本庫內的 metrics.json（被 --metrics 覆寫），不得作產品判定"
        elif raw.get("metrics_sha256") and getattr(specs, "sha256", "") and raw["metrics_sha256"] != specs.sha256:
            table_why = "原始資料是用另一份指標表量的（與目前判定用的 metrics.json 不同），不得作產品判定"
    variants = list(raw.get("variants") or [VARIANT_HOST])
    rows: list[Row] = []
    for mid in raw.get("expect") or [m["id"] for m in raw.get("metrics", [])]:
        spec = specs.get(mid)
        if spec is None:
            raise KeyError(f"原始資料含未知指標：{mid}")
        for variant in variants:
            if variant == VARIANT_PIDNS and not spec.pidns:
                continue
            entry = data.get((mid, variant))
            if void:  # 例如量測期間受測執行檔被改動：整份結果作廢，不輸出任何倍數
                rows.append(_row(spec, variant, VERDICT_INVALID, STATUS_INVALID, [void], [], []))
                continue
            if entry is None:
                rows.append(_row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT,
                                 ["本次未量測（或該環境無法建立）"], [], []))
                continue
            entry_void = void_of(entry)  # 合併多份資料時，被作廢那一份的列各自帶著原因
            if entry_void:
                rows.append(_row(spec, variant, VERDICT_INVALID, STATUS_INVALID, [entry_void], [], []))
                continue
            if table_why:
                rows.append(_row(spec, variant, VERDICT_INSUFFICIENT, STATUS_INSUFFICIENT, [table_why],
                                 _samples(entry.get("base")), _samples(entry.get("cand"))))
                continue
            rows.append(judge_metric(spec, _samples(entry.get("base")), _samples(entry.get("cand")),
                                     limits=lim, calibration=calibration, variant=variant,
                                     profile=entry.get("profile"), params=entry.get("params")))
    check_invariants(rows)
    return rows


def invariant_violations(rows: Iterable[Row | dict[str, Any]]) -> list[str]:
    """永遠成立的不變式；任何違反都代表有人把未達標、作廢或缺資料寫成達標。"""
    bad: list[str] = []
    for r in rows:
        d = r.to_dict() if isinstance(r, Row) else r
        key = f"{d.get('id')}@{d.get('variant', VARIANT_HOST)}"
        verdict = d.get("verdict")
        ratio = d.get("ratio")
        target = d.get("owner_target")
        if verdict not in VERDICTS:
            bad.append(f"{key}：未知判定 {verdict!r}")
        if verdict == VERDICT_ACHIEVED:
            if d.get("status") != STATUS_VALID:
                bad.append(f"{key}：非有效量測卻標達標")
            if ratio is None or target is None or ratio < target:
                bad.append(f"{key}：倍數 {ratio} 未達擁有者目標 {target} 卻標達標")
        if verdict in (VERDICT_INVALID, VERDICT_INSUFFICIENT) and (ratio is not None or d.get("status") == STATUS_VALID):
            bad.append(f"{key}：{verdict} 列不得帶倍數或有效狀態")
        if verdict == VERDICT_CALIBRATION and d.get("calibration") is None:
            bad.append(f"{key}：校準列缺校準資訊")
        if verdict == VERDICT_RELEASE and target is None and d.get("threshold_kind") == "publish":
            bad.append(f"{key}：僅公布列不得判只過本版門檻")
    return bad


def check_invariants(rows: Iterable[Row | dict[str, Any]]) -> None:
    bad = invariant_violations(rows)
    if bad:
        raise AssertionError("判定不變式被違反：" + "；".join(bad))


# ---------------------------------------------------------------- 顯示格式

def fmt_ratio(ratio: float | None) -> str:
    """倍數只截尾不進位：9.9999 顯示 9.99×，不會因四捨五入看起來像達到 10×。"""
    if ratio is None:
        return "—"
    cut = Decimal(repr(float(ratio))).quantize(Decimal("0.01"), rounding=ROUND_DOWN)
    return f"{cut}×"


def fmt_value(value: float | None, unit: str = "") -> str:
    if value is None:
        return "—"
    v = float(value)
    if unit in ("bytes", "KB") or abs(v) >= 1000:
        return f"{v:,.0f}"
    if abs(v) >= 100:
        return f"{v:.1f}"
    if abs(v) >= 1:
        return f"{v:.2f}"
    return f"{v:.3g}"
