"""目標規則 K1～K6（2026-12-25 擁有者改為 95%；與量測規則 K1～K7 分屬不同裁決）：合併兩個平台的 lcov、套用豁免、與目標及門檻比較，輸出判定。

判定三態：PASS（兩平台合併 ≥95% 且每個 crate ≥90%，皆未扣豁免）、FAIL（未達 95%／90%、豁免不合規或 K3 違規）、
INSUFFICIENT（證據不足：缺平台、commit 不同、原始碼對不上、量測失敗、lcov 損壞或不完整…）。
`gate` 是 CI 用的棘輪門檻：達標前未覆蓋數不得比已登記的多（逐 crate）；達標後改以 K1、K2 為下限。
百分比一律以整數運算比較、無條件捨去顯示，絕不因四捨五入把差一點的數字印成目標值。
"""

from __future__ import annotations

import json
import re
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

from . import changed as chg
from . import exemptions as ex
from .lcovfile import STRAY_PROBLEM_MARK, parse_lcov
from .rustsrc import DEFAULT_CRATES, TreeScan, scan_tree

REQUIRED_PLATFORMS = ("linux", "windows")
LABEL = {"linux": "Linux", "windows": "Windows"}
EXEMPT_RATIO_DENOM = 400  # 0.25% ＝ 1/400；以整數比較 n * 400 <= 分母 避免浮點
TARGET_TOTAL_PCT = 95  # K1：兩平台合併、未扣豁免
TARGET_CRATE_PCT = 90  # K2：每個 crate 各自
_SHA40 = re.compile(r"\A[0-9a-f]{40}\Z")
META_FIELDS = (
    ("schema", int), ("platform", str), ("commit", str), ("dirty", bool), ("run_ok", bool),
    ("failed_binaries", list), ("sources", dict), ("coverage_map", dict),
)


@dataclass
class Platform:
    name: str
    path: Path
    lcov: dict[str, dict[int, int]]
    meta: dict


@dataclass
class Counts:
    denominator: int = 0
    covered: int = 0
    exempt: int = 0

    @property
    def uncovered(self) -> int:
        return self.denominator - self.covered

    @property
    def net(self) -> int:
        return self.uncovered - self.exempt


@dataclass
class LineRow:
    file: str
    line: int
    status: str  # covered | uncovered | exempt | excluded
    counts: dict[str, int]
    function: str
    note: str


@dataclass
class Block:
    file: str
    start: int
    end: int
    function: str
    lines: int
    first: str


@dataclass
class Verdict:
    mode: str
    status: str = "FAIL"  # PASS | FAIL | INSUFFICIENT
    present: list[str] = field(default_factory=list)
    missing: list[str] = field(default_factory=list)
    provisional: bool = False
    evidence: list[str] = field(default_factory=list)
    exemption_problems: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)
    crates: dict[str, Counts] = field(default_factory=dict)
    total: Counts = field(default_factory=Counts)
    platform_counts: dict[str, tuple[int, int]] = field(default_factory=dict)
    platform_commits: dict[str, str] = field(default_factory=dict)  # 各平台 manifest 的受測 commit SHA（含失敗／未併入者）
    platform_commit_conflict: bool = False  # 同一平台重複輸入且 commit 不同時為真，不得捏造共同 SHA
    exempt_valid: int = 0
    exempt_cap: int = 0
    blind: list[tuple[str, str, int, int]] = field(default_factory=list)
    not_fakes: list[tuple[str, int, int]] = field(default_factory=list)
    rows: list[LineRow] = field(default_factory=list)
    blocks: list[Block] = field(default_factory=list)
    files: dict[str, Counts] = field(default_factory=dict)
    ratchet: list[str] = field(default_factory=list)  # gate 的逐 crate 說明
    ratchet_status: str = ""  # "" | 通過 | 失敗 | 未登記 | 未判定
    ratchet_problems: list[str] = field(default_factory=list)
    basis: str = ""
    have_numbers: bool = False
    partial_crates: bool = False  # True＝只評估了五個 K1 crate 的子集合（或含非 K1 crate），僅供局部診斷、不得發整包 PASS
    missing_crates: list[str] = field(default_factory=list)
    extra_crates: list[str] = field(default_factory=list)
    base_ref: str = ""  # K3：PR 模式的 base 參照（空字串＝非 PR 模式，不檢查 K3）
    k3_changed: int = 0  # K3：改動且在分母內的可執行行數
    k3_violations: list[tuple[str, int]] = field(default_factory=list)  # 改動、未覆蓋、沒有登記理由的行
    k3_undecided: str = ""  # K3 無法判定時的原因（空字串＝已判定或未觸及 crates/*/src）
    target_reached_flag: bool = False  # 門檻檔宣告目標已達成（gate 改以 K1、K2 為下限）
    floor_status: str = ""  # "" | 通過 | 失敗（gate 在 target_reached 時的 K1／K2 下限判定）
    floor_problems: list[str] = field(default_factory=list)

    def crate_denominator(self, crate: str) -> int:
        """目標判定用的分母：LLVM coverage map 記錄的可執行行聯集（與 K1、K5 同分母）。"""
        cc = self.crates.get(crate)
        return cc.denominator if cc else 0

    @property
    def total_denominator(self) -> int:
        return self.total.denominator

    @property
    def k1_met(self) -> bool:
        return target_met(self.total.covered, self.total_denominator, TARGET_TOTAL_PCT)

    def k2_unmet(self) -> list[str]:
        check = DEFAULT_CRATES if not self.partial_crates else tuple(self.crates)
        return [
            c
            for c in check
            if not target_met(self.crates[c].covered if c in self.crates else 0, self.crate_denominator(c), TARGET_CRATE_PCT)
        ]

    @property
    def commit(self) -> str | None:
        """兩平台皆已載入且兩者 commit 皆為合法、非空的 40 碼小寫十六進位 SHA 且相等時回傳共同 SHA；否則一律回 None。"""
        if self.missing or self.platform_commit_conflict:
            return None
        vals = [self.platform_commits.get(n) for n in REQUIRED_PLATFORMS]
        if not all(is_valid_sha40(c) for c in vals):
            return None
        return vals[0] if vals[0] == vals[1] else None

    @property
    def target_met(self) -> bool:
        return not self.partial_crates and self.have_numbers and self.k1_met and not self.k2_unmet()

    @property
    def exit_code(self) -> int:
        """judge：0 達標／1 未達 95%／90% 目標／3 證據不足。gate：0 棘輪（或達標後的 K1／K2 下限）通過／1 失敗／3 證據不足（缺平台但已 --allow-missing 者以棘輪為準）。"""
        if self.evidence or not self.present:
            return 3
        if self.mode == "gate":
            failed = self.exemption_problems or self.ratchet_status == "失敗" or self.floor_status == "失敗" or self.k3_violations
            return 1 if failed else 0
        return {"PASS": 0, "FAIL": 1}.get(self.status, 3)


def is_valid_sha40(value: object) -> bool:
    """檢查是否為合法、非空的 40 碼小寫十六進位 git commit SHA。"""
    return isinstance(value, str) and bool(_SHA40.match(value))


def _pct(a: int, b: int) -> str:
    """覆蓋率顯示：整數運算、小數第二位無條件捨去（顯示值永不高於實際值，94.996% 不會印成 95.00%）。"""
    if not b:
        return "—"
    hundredths = (10000 * a) // b
    return f"{hundredths // 100}.{hundredths % 100:02d}%"


def target_met(covered: int, denominator: int, pct: int) -> bool:
    """covered/denominator ≥ pct%，整數比較；分母為 0 不成立（沒有可執行行就沒有證據）。"""
    return denominator > 0 and covered * 100 >= pct * denominator


def lines_short(covered: int, denominator: int, pct: int) -> int:
    """到 pct% 還差幾行（需要再多測到幾行）；已達成為 0。"""
    return max(0, (pct * denominator + 99) // 100 - covered)


# ---------------------------------------------------------------------------------------
# 載入
# ---------------------------------------------------------------------------------------
@dataclass
class _ManifestLoad:
    """單次讀取輸入目錄 meta.json 的結果，供診斷 SHA 記錄、降級判斷與 Platform 載入共用，避免兩讀之間換版分歧。"""

    path: Path
    is_dir: bool
    exists: bool
    meta: dict | None = None
    error: str | None = None


def _bad_fields(meta: dict) -> list[str]:
    """manifest 必備欄位中缺少或型別不對者。"""
    return [k for k, typ in META_FIELDS if not isinstance(meta.get(k), typ)]


def _read_manifest(path: Path) -> _ManifestLoad:
    p = Path(path)
    if not p.is_dir():
        return _ManifestLoad(p, is_dir=False, exists=False, error=f"{p} 不是目錄（輸入路徑不存在？）")
    meta_p = p / "meta.json"
    if not meta_p.is_file():
        return _ManifestLoad(p, is_dir=True, exists=False)
    try:
        meta = json.loads(meta_p.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:  # ValueError 含 JSON 與 UTF-8 解碼錯誤
        return _ManifestLoad(p, is_dir=True, exists=True, error=f"{meta_p} 不是合法 JSON：{exc}")
    if not isinstance(meta, dict):
        return _ManifestLoad(p, is_dir=True, exists=True, error=f"{meta_p} 頂層必須是物件")
    return _ManifestLoad(p, is_dir=True, exists=True, meta=meta)


def _load_platform_from_manifest(ml: _ManifestLoad, crates: tuple[str, ...]) -> tuple[Platform | None, list[str]]:
    if not ml.is_dir:
        return None, [ml.error or f"{ml.path} 不是目錄（輸入路徑不存在？）"]
    lcov_p, meta_p = ml.path / "lcov.info", ml.path / "meta.json"
    if not lcov_p.is_file() or not ml.exists:
        return None, [f"{ml.path} 缺少 lcov.info 或 meta.json"]
    if ml.error is not None or ml.meta is None:
        return None, [ml.error or f"{meta_p} 無法讀取"]
    meta = ml.meta
    errs = [f"{meta_p} 欄位 {k} 缺少或型別不對" for k in _bad_fields(meta)]
    if errs:
        return None, errs
    if meta["schema"] != 1 or meta["platform"] not in REQUIRED_PLATFORMS:
        return None, [f"{meta_p} schema／platform 不認得（{meta['schema']!r}／{meta['platform']!r}）"]
    lcov, stats = parse_lcov(lcov_p.read_text(encoding="utf-8", errors="replace"), crates)
    if stats["bad_lines"]:
        return None, [f"{lcov_p} lcov.info 損壞：{stats['bad_lines']} 列無法解析或記錄不完整（整份拒收，不清洗後當證據）"]
    return Platform(meta["platform"], ml.path, lcov, meta), []


def load_platform(path: Path, crates: tuple[str, ...]) -> tuple[Platform | None, list[str]]:
    return _load_platform_from_manifest(_read_manifest(Path(path)), crates)


def _selfcheck_ok(meta: dict) -> bool:
    sc = meta.get("selfcheck")
    return isinstance(sc, dict) and sc.get("ok") is True


def _unmeasured_reason_from_manifest(ml: _ManifestLoad) -> tuple[str | None, str | None]:
    """依已讀取的單份 manifest 判斷輸出目錄是否「自己表明」沒有成功量測，回傳（平台或 None, 原因），供 gate 降為「未量」；
    其他情況原因回 None，交由 _load_platform_from_manifest 與 evaluate 嚴格驗證。只有兩種算自己表明：目錄存在但沒有
    meta.json；完好的 manifest 寫著 run_ok 為假。宣稱成功、型別損壞、路徑不存在一律不降級。
    """
    if not ml.is_dir:
        return None, None  # 呼叫端的路徑錯誤，不是「未量」
    if not ml.exists:
        return None, "沒有 meta.json（量測沒有完成）"
    meta = ml.meta
    if not (
        isinstance(meta, dict)
        and not _bad_fields(meta)
        and isinstance(meta.get("selfcheck"), dict)
        and meta["schema"] == 1
        and meta["platform"] in REQUIRED_PLATFORMS
        and meta["run_ok"] is False
    ):
        return None, None
    why = ["run_ok 為假"]
    if meta["failed_binaries"]:
        why.append("失敗項目：" + ", ".join(map(str, meta["failed_binaries"])))
    if not _selfcheck_ok(meta):
        why.append("子行程計數自檢未通過或未執行")
    if not (ml.path / "lcov.info").is_file():
        why.append("沒有 lcov.info")
    return meta["platform"], "量測失敗（" + "；".join(why) + "）"


def _success_contradictions(meta: dict) -> list[str]:
    """run_ok 為真時，manifest 不得同時記著量測端會使它為假的事（自檢另行檢查）。

    量測端（runner）的 run_ok 要求：無失敗項目、合併與匯出成功、無空計數檔、無匯出警告；這些情況各會寫一條
    problems，唯一能與成功並存的訊息是「計數檔未歸位」。
    """
    out: list[str] = []
    if meta["failed_binaries"]:
        out.append(f"列有失敗項目（{', '.join(map(str, meta['failed_binaries']))}）")
    profraw = meta.get("profraw")
    if profraw is not None:
        good = profraw.get("good") if isinstance(profraw, dict) else None
        if not (isinstance(good, int) and good > 0 and profraw.get("empty") == 0):
            out.append("profraw 顯示沒有可用的計數檔或有空的計數檔")
    lcov = meta.get("lcov")
    if lcov is not None and not (isinstance(lcov, dict) and lcov.get("bad_lines") == 0):
        out.append("lcov.bad_lines 不為 0")
    problems = meta.get("problems", [])
    if not isinstance(problems, list):
        out.append("problems 欄位型別不對")
    else:
        allowed = re.compile(rf"\d+ {STRAY_PROBLEM_MARK}")
        out.extend(f"記有問題：{x}" for x in problems if not allowed.match(str(x)))
    return out


# ---------------------------------------------------------------------------------------
# 評估
# ---------------------------------------------------------------------------------------
def evaluate(
    root: Path,
    inputs: list[Path],
    *,
    mode: str = "judge",
    crates: tuple[str, ...] = DEFAULT_CRATES,
    exemptions_path: Path | None = None,
    thresholds_path: Path | None = None,
    base_thresholds_path: Path | None = None,
    allow_dirty: bool = False,
    allow_missing: tuple[str, ...] = (),
    scan: TreeScan | None = None,
    base_ref: str | None = None,
    head_ref: str | None = None,
) -> Verdict:
    if head_ref is not None and not base_ref:
        raise ValueError("--head-ref 只能搭配 --base-ref（PR 模式 K3）使用")
    v = Verdict(mode=mode)
    missing_crates = [c for c in DEFAULT_CRATES if c not in crates]
    extra_crates = [c for c in crates if c not in DEFAULT_CRATES]
    v.missing_crates = missing_crates
    v.extra_crates = extra_crates
    v.partial_crates = bool(missing_crates or extra_crates)
    if v.partial_crates:
        parts: list[str] = []
        if missing_crates:
            parts.append(f"缺少 {'、'.join(missing_crates)}")
        if extra_crates:
            parts.append(f"含非 K1 crate {'、'.join(extra_crates)}")
        v.evidence.append(
            f"局部結果（僅納入 {'、'.join(crates) or '無'}；{'，'.join(parts)}）：正式通過判定須核對完整五個 crate，不作整包 PASS"
        )
    scan = scan or scan_tree(root, crates)
    plats: dict[str, Platform] = {}
    # 只有 gate 且明確 --allow-missing 的平台，才可把「自己表明量測沒成功」的輸入降為未量（K7）；judge 一律當證據問題
    allowed = set(allow_missing) if mode == "gate" else set()
    unmeasured: dict[str, str] = {}
    skipped: Counter[str] = Counter()  # 具名降級的輸入份數
    anonymous: list[Path] = []  # 沒有 meta.json、無法得知平台的輸入
    for d in inputs:
        ml = _read_manifest(Path(d))
        if ml.meta is not None:
            seen_plat, seen_commit = ml.meta.get("platform"), ml.meta.get("commit")
            if seen_plat in REQUIRED_PLATFORMS and isinstance(seen_commit, str):
                if seen_plat in v.platform_commits and v.platform_commits[seen_plat] != seen_commit:
                    v.platform_commit_conflict = True
                else:
                    v.platform_commits[seen_plat] = seen_commit
        if allowed:
            name, why = _unmeasured_reason_from_manifest(ml)
            if why is not None and (name is None or name in allowed):
                v.notes.append(f"不併入 {d} 的資料：{why}")
                if name is None:
                    anonymous.append(ml.path)
                else:
                    unmeasured[name] = why
                    skipped[name] += 1
                continue
        p, errs = _load_platform_from_manifest(ml, crates)
        if p is None:
            v.evidence.extend(errs)
        elif p.name in plats:
            v.evidence.append(f"平台 {p.name} 重複提供（{plats[p.name].path} 與 {p.path}）")
        else:
            plats[p.name] = p
    v.present = [n for n in REQUIRED_PLATFORMS if n in plats]
    v.missing = [n for n in REQUIRED_PLATFORMS if n not in plats]
    for n in v.missing:
        why = unmeasured.get(n, f"沒有 {n} 平台的 lcov 與 manifest")
        if n in allowed:
            v.provisional = True
            v.notes.append(f"{LABEL[n]} 未量：{why}；總數證據不足（已 --allow-missing {n}，只做暫時門檻）")
        else:
            v.evidence.append(f"{LABEL[n]} 未量：{why}（缺平台一律證據不足，不得以單一平台數字當總數）")
    for name, n in sorted(skipped.items()):
        if n + (name in plats) > 1:
            v.evidence.append(f"平台 {name} 重複提供（含量測失敗的輸入），不得丟掉其中一份後照常判定")
    slots = [n for n in v.missing if n in allowed and n not in unmeasured]
    if len(anonymous) > len(slots):
        v.evidence.append(
            f"有 {len(anonymous)} 個沒有 meta.json 的輸入目錄（{', '.join(map(str, anonymous))}），"
            f"超過允許缺席且尚未交代原因的平台數 {len(slots)}"
        )
    if not plats:
        v.status = "INSUFFICIENT"
        return v
    for e in scan.errors:
        v.evidence.append(f"原始碼結構掃描失敗：{e}")
    for p in plats.values():
        if not is_valid_sha40(p.meta["commit"]):
            v.evidence.append(
                f"commit 無效（{p.name}）：manifest 的 commit 必須是 40 碼小寫十六進位 SHA，實際為 {p.meta['commit']!r}"
            )
    commits = {p.name: p.meta["commit"] for p in plats.values()}
    if len(set(commits.values())) > 1:
        v.evidence.append("commit 不同：" + "、".join(f"{k}={(c[:12] if c else '（空）')}" for k, c in sorted(commits.items())))
    for p in plats.values():
        if not p.meta["run_ok"]:
            failed = p.meta["failed_binaries"]
            v.evidence.append(f"量測失敗（{p.name}）：測試紅燈或未跑完，不得以重跑掩蓋；失敗項目：{', '.join(map(str, failed)) or '（未列出）'}")
        else:
            v.evidence.extend(f"manifest 自相矛盾（{p.name}）：run_ok 為真卻{why}" for why in _success_contradictions(p.meta))
        if not _selfcheck_ok(p.meta):
            sc = p.meta.get("selfcheck")
            why = sc.get("message") if isinstance(sc, dict) else "未執行"
            v.evidence.append(f"量測失敗（{p.name}）：子行程計數自檢未通過或未執行（{why}）")
        if p.meta["dirty"] and not allow_dirty:
            v.evidence.append(f"工作樹不乾淨（{p.name}）：量測時有未提交的變更")
        # 與量測時記下的 coverage map 清單核對：檔案或 DA 列在匯出之後不見了（截斷、改寫）就看得出來
        measured = {r: c for r, c in p.meta["coverage_map"].items() if r.split("/")[1:2] and r.split("/")[1] in crates}
        loaded_map = {r: len(lines) for r, lines in p.lcov.items()}
        if measured != loaded_map:
            diff = sorted(r for r in set(measured) | set(loaded_map) if measured.get(r) != loaded_map.get(r))
            v.evidence.append(f"{p.name} 的 lcov.info 與量測時的 coverage map 清單不符：{len(diff)} 個檔案（{', '.join(diff[:5])}）")
        for rel, lines in sorted(p.lcov.items()):
            if rel not in scan.files:
                v.evidence.append(f"對不上目前的原始碼：{rel}（{p.name} 的 lcov 引用目前樹中不存在的檔案）")
                continue
            want = p.meta["sources"].get(rel)
            if want is None:
                v.evidence.append(f"對不上目前的原始碼：{rel}（{p.name} 的 manifest 沒有此檔）")
            elif want != scan.sha256(rel):
                v.evidence.append(f"對不上目前的原始碼：{rel}（{p.name} 量測後內容已改變）")
            if lines and max(lines) > scan.n_lines(rel):
                v.evidence.append(f"對不上目前的原始碼：{rel} 的 DA 行 {max(lines)} 超出檔案行數 {scan.n_lines(rel)}")
    # 逐平台缺檔檢查：不因另一平台缺席而停用（少連結、少量一個 object、空資料都會讓分母無聲變小）
    for p in plats.values():
        have = {rel for rel, lines in p.lcov.items() if any(scan.exclusion(rel, ln) is None for ln in lines)}
        if not have:
            v.evidence.append(f"{p.name} 的 lcov 沒有任何產品碼行（空資料不能當證據）")
        for rel in scan.expected_function_files(p.name):
            if rel not in have:
                v.evidence.append(f"{rel} 含產品碼函式且 {p.name} 會編譯，但未出現在 {p.name} 的 lcov（少連結或少量一個 object）")
    union_files = {rel for p in plats.values() for rel, lines in p.lcov.items() if lines}
    if not v.missing:
        for rel in scan.product_function_files():
            if rel not in union_files:
                v.evidence.append(f"{rel} 含產品碼函式，但未出現在任何平台的 lcov（少連結或少量一個 object）")
    # ---- 數字 ----
    counts: dict[tuple[str, int], dict[str, int]] = {}
    excluded_rows: dict[tuple[str, int], dict[str, int]] = {}
    per_platform: dict[str, Counts] = {n: Counts() for n in plats}
    for p in plats.values():
        for rel, lines in p.lcov.items():
            if rel not in scan.files:
                continue
            for ln, c in lines.items():
                key = (rel, ln)
                if scan.exclusion(rel, ln):
                    excluded_rows.setdefault(key, {})[p.name] = c
                    continue
                counts.setdefault(key, {})[p.name] = c
                pc = per_platform[p.name]
                pc.denominator += 1
                pc.covered += 1 if c > 0 else 0
    v.platform_counts = {n: (c.covered, c.denominator) for n, c in per_platform.items()}
    covered = {k: any(x > 0 for x in m.values()) for k, m in counts.items()}
    # ---- 豁免 ----
    loaded = ex.load(exemptions_path)
    for err in loaded.errors:
        v.exemption_problems.append(f"豁免檔不合規：{err}")
    resolved = ex.resolve(loaded.entries, scan)
    valid: dict[tuple[str, int], ex.Entry] = {}
    for r in resolved:
        if r.problem:
            v.exemption_problems.append(f"失效豁免：{r.entry.file} {r.entry.function}（第 {r.entry.index + 1} 筆）{r.problem}")
            continue
        key = (r.entry.file, r.line or 0)
        if key not in counts:
            if v.missing:
                v.notes.append(f"豁免 {r.entry.file}:{r.line} 不在目前量到的分母內，缺平台無法判定是否失效")
            else:
                v.exemption_problems.append(f"失效豁免：{r.entry.file}:{r.line}（{r.entry.function}）該行不在分母內（不是可執行行）")
            continue
        if covered[key]:
            v.exemption_problems.append(
                f"過期豁免：{r.entry.file}:{r.line}（{r.entry.function}）這一行已被執行到，請從登記檔移除（第 {r.entry.index + 1} 筆）"
            )
            continue
        valid[key] = r.entry
    # ---- 彙整 ----
    for c in crates:
        v.crates[c] = Counts()
    for (rel, ln), m in counts.items():
        crate = rel.split("/")[1]
        cc = v.crates.setdefault(crate, Counts())
        fc = v.files.setdefault(rel, Counts())
        cc.denominator += 1
        fc.denominator += 1
        if covered[(rel, ln)]:
            cc.covered += 1
            fc.covered += 1
        elif (rel, ln) in valid:
            cc.exempt += 1
            fc.exempt += 1
    for cc in v.crates.values():
        v.total.denominator += cc.denominator
        v.total.covered += cc.covered
        v.total.exempt += cc.exempt
    v.exempt_valid = v.total.exempt
    v.exempt_cap = v.total.denominator // EXEMPT_RATIO_DENOM
    if v.exempt_valid * EXEMPT_RATIO_DENOM > v.total.denominator:
        v.exemption_problems.append(f"豁免超過分母的 0.25%：{v.exempt_valid} 行 > 上限 {v.exempt_cap} 行（分母 {v.total.denominator} 行）")
    v.have_numbers = v.total.denominator > 0
    # ---- 逐行與區塊（報告用）----
    for (rel, ln), m in sorted(counts.items()):
        fn = scan.function_at(rel, ln)
        if covered[(rel, ln)]:
            st, note = "covered", ""
        elif (rel, ln) in valid:
            e = valid[(rel, ln)]
            st, note = "exempt", f"{e.category}：{e.reason}"
        else:
            st, note = "uncovered", ""
        v.rows.append(LineRow(rel, ln, st, m, fn, note))
    for (rel, ln), m in sorted(excluded_rows.items()):
        v.rows.append(LineRow(rel, ln, "excluded", m, scan.function_at(rel, ln), scan.exclusion(rel, ln) or ""))
    v.rows.sort(key=lambda r: (r.file, r.line))
    cur: Block | None = None
    for r in v.rows:
        if r.status == "excluded":
            continue
        if r.status == "covered":
            cur = None
            continue
        if r.status == "exempt":
            continue
        if cur is not None and cur.file == r.file and cur.function == r.function:
            cur.end = r.line
            cur.lines += 1
        else:
            cur = Block(r.file, r.line, r.line, r.function, 1, scan.line_text(r.file, r.line).strip())
            v.blocks.append(cur)
    # ---- 盲區：產品碼函式本體沒有任何 lcov 行（疑似未實例化的泛型）；缺平台時不判定 ----
    if not v.missing:
        have: dict[str, list[int]] = {}
        for rel, ln in counts:
            have.setdefault(rel, []).append(ln)
        for rel in sorted(union_files):
            if rel not in scan.files or scan.file_excluded(rel):
                continue
            lines_sorted = sorted(have.get(rel, []))
            for f in scan.product_functions(rel):
                if not any(f.start <= ln <= f.end for ln in lines_sorted):
                    v.blind.append((rel, f.name, f.start, f.end))
    v.not_fakes = [(s.file, s.start, s.end) for s in scan.not_test_fakes]
    if base_ref:
        _k3(v, root, base_ref, head_ref or "HEAD", crates, scan, plats, counts, covered, valid)
    if plats:
        for c in crates:
            if v.crates[c].denominator == 0:
                v.evidence.append(f"crate {c} 沒有任何可執行行（分母為 0）：沒有證據，不能判定該 crate 達到 {TARGET_CRATE_PCT}%")
    # ---- 判定 ----
    if v.evidence:
        v.status = "INSUFFICIENT"
    elif v.provisional:
        v.status = "INSUFFICIENT"  # 缺平台：總數不成立
    else:
        v.status = "PASS" if (not v.exemption_problems and not v.k3_violations and v.target_met) else "FAIL"
    if mode == "gate":
        _gate(v, crates, thresholds_path, base_thresholds_path)
    return v


def _k3(
    v: Verdict,
    root: Path,
    base_ref: str,
    head_ref: str,
    crates: tuple[str, ...],
    scan: TreeScan,
    plats: dict[str, Platform],
    counts: dict,
    covered: dict,
    valid: dict,
) -> None:
    """K3（N1～N4）：相對 base 的新增側產品行（git diff --find-renames --unified=0 ∩ 兩平台聯集 DA）
    必須被測到，測不到的以既有豁免格式逐行登記理由。兩平台資料不齊全時，只要差異碰到 crates/*/src 一律回無法判定。
    """
    v.base_ref = base_ref
    cs = chg.compute(root, base_ref, crates, {rel: scan.sha256(rel) for rel in scan.files}, head_ref=head_ref)
    if cs.head_commit:
        for p in plats.values():
            if p.meta["commit"] != cs.head_commit:
                got = p.meta["commit"][:12] if p.meta["commit"] else "（空）"
                v.evidence.append(
                    f"目標 K3：{p.name} 的量測 commit（{got}）與受測 commit（{cs.head_commit[:12]}）不同，"
                    f"不得把其他版本的覆蓋次數套用到本次 PR 差異"
                )
    v.evidence.extend(cs.errors)
    if cs.errors:
        v.k3_undecided = "；".join(cs.errors)
        return
    if not cs.touched_src:
        v.notes.append("目標 K3：沒有改到 crates/*/src，略過 K3")
        return
    missing_names = [LABEL[n] for n in REQUIRED_PLATFORMS if n in v.missing or n not in plats]
    failed_names = [
        LABEL[n]
        for n in REQUIRED_PLATFORMS
        if n not in v.missing and n in plats and (not plats[n].meta["run_ok"] or not _selfcheck_ok(plats[n].meta))
    ]
    if missing_names or failed_names:
        parts: list[str] = []
        if missing_names:
            parts.append(f"缺少 {'、'.join(missing_names)}")
        if failed_names:
            parts.append(f"{'、'.join(failed_names)} 量測未成功")
        reason = f"兩平台資料不齊全（{'；'.join(parts)}），差異碰到 crates/*/src"
        v.k3_undecided = reason
        v.evidence.append(f"目標 K3 無法判定：{reason}")
        return
    for rel in sorted(cs.lines):
        if rel not in scan.files or scan.file_excluded(rel):
            continue
        for ln in sorted(cs.lines[rel]):
            if scan.exclusion(rel, ln) is not None:
                continue  # 測試模組、假實作、測試掛鉤照既有結構排除
            key = (rel, ln)
            if key not in counts:
                continue  # 不在兩平台聯集 LLVM DA 內 → 非可執行行（如純註解、空白）
            v.k3_changed += 1
            if covered[key] or key in valid:
                continue
            v.k3_violations.append(key)


def _load_thresholds(path: Path | None) -> tuple[dict[str, dict[str, int]] | None, list[str]]:
    if path is None:
        return None, ["沒有提供門檻檔（--thresholds）"]
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return None, [f"無法讀取門檻檔 {path}：{exc}"]
    base = data.get("baseline") if isinstance(data, dict) and data.get("schema") == 1 else None
    if not isinstance(base, dict):
        return None, [f"門檻檔 {path} 格式不對（需要 {{\"schema\": 1, \"baseline\": {{基準: {{crate: 數字}}}}}}）"]
    out: dict[str, dict[str, int]] = {}
    for basis, per in base.items():
        if not isinstance(per, dict) or any(isinstance(x, bool) or not isinstance(x, int) or x < 0 for x in per.values()):
            return None, [f"門檻檔 {path} 的基準 {basis!r} 必須是 crate → 非負整數"]
        out[basis] = dict(per)
    return out, []


def _target_flag(path: Path | None) -> tuple[bool, list[str]]:
    """門檻檔的 `target_reached`：缺省為 False；存在就必須是布林（型別不對是證據問題，不猜）。讀不到檔由 _load_thresholds 報告。"""
    if path is None:
        return False, []
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False, []
    if not isinstance(data, dict) or "target_reached" not in data:
        return False, []
    flag = data["target_reached"]
    if not isinstance(flag, bool):
        return False, [f"門檻檔 {path} 的 target_reached 必須是布林（實際 {flag!r}）"]
    return flag, []


def _floor(v: Verdict) -> None:
    """目標已達成後的下限判定：兩平台合併 ≥95%（K1）且每個 crate ≥90%（K2），未扣豁免；棘輪不再當依據。"""
    problems: list[str] = []
    if not v.k1_met:
        t = v.total
        problems.append(
            f"合計覆蓋率 {_pct(t.covered, v.total_denominator)} 低於下限 {TARGET_TOTAL_PCT}%"
            f"（還差 {lines_short(t.covered, v.total_denominator, TARGET_TOTAL_PCT)} 行）"
        )
    for c in v.k2_unmet():
        den = v.crate_denominator(c)
        problems.append(
            f"crate {c} 覆蓋率 {_pct(v.crates[c].covered, den)} 低於下限 {TARGET_CRATE_PCT}%"
            f"（還差 {lines_short(v.crates[c].covered, den, TARGET_CRATE_PCT)} 行）"
        )
    v.floor_problems = problems
    v.floor_status = "失敗" if problems else "通過"


def _gate(v: Verdict, crates: tuple[str, ...], thresholds_path: Path | None, base_path: Path | None) -> None:
    if v.evidence:
        v.ratchet_status = "未判定"
        return
    basis = "union" if not v.missing else "+".join(v.present)
    v.basis = basis
    cur, errs = _load_thresholds(thresholds_path)
    if cur is None:
        v.ratchet_status = "未登記"
        v.ratchet_problems.extend(errs)
        v.evidence.extend(errs)
        v.status = "INSUFFICIENT"
        return
    flag, ferrs = _target_flag(thresholds_path)
    base_flag, bferrs = _target_flag(base_path)
    if ferrs or bferrs:
        v.ratchet_status = "未判定"
        v.ratchet_problems.extend(ferrs + bferrs)
        v.evidence.extend(ferrs + bferrs)
        v.status = "INSUFFICIENT"
        return
    v.target_reached_flag = flag
    failed = False
    if base_flag and not flag:
        failed = True
        v.floor_problems.append("base 分支已宣告目標達成（target_reached），本分支不得撤銷：退回棘輪等於放寬")
    if flag:
        if v.provisional:
            msg = "門檻檔宣告目標已達成（target_reached）但缺平台：無法驗證 K1／K2 下限，證據不足"
            v.floor_status = "未判定"
            v.evidence.append(msg)
            v.status = "INSUFFICIENT"
            return
        _floor(v)
        v.ratchet_status = ""
        failed = failed or v.floor_status == "失敗"
    else:
        table = cur.get(basis)
        if table is None:
            v.ratchet_status = "未登記"
            msg = f"門檻檔沒有登記基準 {basis!r}（兩平台都量到時要用 union；缺平台只在 --allow-missing 時用該平台名稱）"
            v.ratchet_problems.append(msg)
            v.evidence.append(msg)
            v.status = "INSUFFICIENT"
            return
        for c in crates:
            net = v.crates[c].net if c in v.crates else 0
            reg = table.get(c)
            if reg is None:
                msg = f"crate {c}：門檻檔的基準 {basis!r} 沒有登記此 crate"
                v.ratchet_problems.append(msg)
                v.evidence.append(msg)
                v.status = "INSUFFICIENT"
                v.ratchet_status = "未登記"
                return
            if net > reg:
                failed = True
                v.ratchet.append(f"crate {c}：淨未覆蓋 {net} 超過登記的 {reg}")
            else:
                v.ratchet.append(f"crate {c}：淨未覆蓋 {net} ≤ 登記的 {reg}" + ("（可往下調）" if net < reg else ""))
        if not v.provisional and not v.partial_crates and v.target_met:
            failed = True
            v.ratchet_problems.append(
                f"兩平台完整覆蓋率已達 {TARGET_TOTAL_PCT}%／{TARGET_CRATE_PCT}% 目標，"
                f"必須於同一變更在門檻檔登記 target_reached: true 以鎖定下限（K4），不得維持棘輪放行"
            )
    if base_path is not None:
        base, berr = _load_thresholds(base_path)
        if base is None:
            v.ratchet_problems.extend(berr)
            failed = True
        else:
            for b, per in cur.items():
                for c, val in per.items():
                    old = base.get(b, {}).get(c)
                    if old is not None and val > old:
                        failed = True
                        v.ratchet_problems.append(f"門檻被調高：基準 {b} 的 {c} 從 {old} 調到 {val}（只能往下調）")
    if flag:
        if v.floor_status != "失敗" and failed:
            v.floor_status = "失敗"
    else:
        v.ratchet_status = "失敗" if failed else "通過"
        if base_flag and not flag:
            v.ratchet_status = "失敗"


# ---------------------------------------------------------------------------------------
# 輸出
# ---------------------------------------------------------------------------------------
def render(v: Verdict) -> str:
    out: list[str] = []
    out.append(f"覆蓋率判定（{v.mode}；量測規則 K1～K7、目標規則 K1～K6）")
    label = {
        "PASS": f"判定：達標（合併 ≥{TARGET_TOTAL_PCT}% 且每個 crate ≥{TARGET_CRATE_PCT}%）",
        "FAIL": f"判定：未達 {TARGET_TOTAL_PCT}%／{TARGET_CRATE_PCT}% 目標",
        "INSUFFICIENT": "判定：證據不足（局部結果）" if v.partial_crates else "判定：證據不足",
    }[v.status]
    out.append(label)
    for n in v.missing:
        out.append(f"{LABEL[n]} 未量")
    for line in v.notes:
        out.append(f"注意：{line}")
    if v.evidence:
        out.append("證據問題：")
        out.extend(f"  - {e}" for e in v.evidence)
    scope = ""
    if v.partial_crates and v.provisional:
        scope = f"[局部結果，僅含 {'＋'.join(v.crates) or '無'}；僅 {'＋'.join(v.present)}，非整包總數]"
    elif v.partial_crates:
        scope = f"[局部結果，僅含 {'＋'.join(v.crates) or '無'}，非整包總數]"
    elif v.provisional:
        scope = f"[僅 {'＋'.join(v.present)}，非總數]"
    elif v.status == "INSUFFICIENT":
        scope = "[證據不足，僅供參考，不是總數]"
    if v.have_numbers:
        t = v.total
        out.append(f"未扣豁免{scope}：覆蓋 {t.covered}/{t.denominator}（{_pct(t.covered, t.denominator)}）")
        out.append(f"扣除後{scope}：覆蓋 {t.covered + t.exempt}/{t.denominator}（{_pct(t.covered + t.exempt, t.denominator)}）")
    else:
        out.append(f"未扣豁免{scope}：（沒有可用的分母）")
        out.append(f"扣除後{scope}：（沒有可用的分母）")
    for n in REQUIRED_PLATFORMS:
        if n in v.platform_counts:
            a, b = v.platform_counts[n]
            c_txt = f"；commit {v.platform_commits[n] or '（空）'}" if n in v.platform_commits else ""
            out.append(f"平台 {n}：覆蓋 {a}/{b}（{_pct(a, b)}）{c_txt}")
        else:
            c_txt = f"（commit {v.platform_commits[n] or '（空）'}）" if n in v.platform_commits else ""
            out.append(f"平台 {n}：未量{c_txt}")
    out.append(f"豁免：{v.exempt_valid} 行（上限 {v.exempt_cap} 行＝分母 0.25%）")
    for p in v.exemption_problems:
        out.append(f"  ! {p}")
    if v.have_numbers:
        t = v.total
        den = v.total_denominator
        out.append(
            f"合計{scope}：總行數 {den}，覆蓋 {t.covered}，未覆蓋 {den - t.covered}，覆蓋率 {_pct(t.covered, den)}，"
            f"距 {TARGET_TOTAL_PCT}% 還差 {lines_short(t.covered, den, TARGET_TOTAL_PCT)} 行"
        )
    for c, cc in v.crates.items():
        den = v.crate_denominator(c)
        out.append(
            f"crate {c}：總行數 {den}，覆蓋 {cc.covered}，未覆蓋 {den - cc.covered}，豁免 {cc.exempt}，淨未覆蓋 {cc.net}，"
            f"覆蓋率 {_pct(cc.covered, den)}，距 {TARGET_TOTAL_PCT}% 還差 {lines_short(cc.covered, den, TARGET_TOTAL_PCT)} 行，"
            f"距 {TARGET_CRATE_PCT}% 還差 {lines_short(cc.covered, den, TARGET_CRATE_PCT)} 行"
        )
    if v.base_ref:
        if v.k3_undecided:
            out.append(f"目標 K3（PR 模式，base {v.base_ref}）：無法判定（{v.k3_undecided}）")
        else:
            out.append(
                f"目標 K3（PR 模式，base {v.base_ref}）：改動且在分母內的可執行行 {v.k3_changed} 行，"
                f"未覆蓋且未登記理由 {len(v.k3_violations)} 行"
            )
            out.extend(f"  ! 目標 K3 違規 {f}:{ln}" for f, ln in v.k3_violations)
    if v.blind:
        out.append(f"未被 coverage map 記錄的產品碼函式：{len(v.blind)} 個（疑似從未實例化的泛型，不在 LLVM coverage map 內，未計入上列分母）")
        out.extend(f"  - {f}:{a}-{b} {n}" for f, n, a, b in v.blind[:20])
    if v.not_fakes:
        lines = sum(b - a + 1 for _, a, b in v.not_fakes)
        out.append(f"未納入分母：{len(v.not_fakes)} 處 cfg(not(feature = \"test-fakes\")) 產品碼（約 {lines} 實體行）在 --all-features 量測下不會編譯，具名列出供另行建置量測")
    if v.mode == "gate":
        if v.floor_status:
            out.append(f"門檻（下限）：{v.floor_status}（目標已達成，改以 K1 合併 ≥{TARGET_TOTAL_PCT}%、K2 每個 crate ≥{TARGET_CRATE_PCT}% 為下限）")
        out.extend(f"  ! {p}" for p in v.floor_problems)
        if v.ratchet_status:
            out.append(f"門檻（棘輪）：{v.ratchet_status}" + (f"（基準 {v.basis}）" if v.basis else ""))
        out.extend(f"  {r}" for r in v.ratchet)
        out.extend(f"  ! {p}" for p in v.ratchet_problems)
        if (v.status != "INSUFFICIENT" or v.provisional) and not v.target_reached_flag:
            out.append(f"棘輪只保證不退步；通過不代表已達 {TARGET_TOTAL_PCT}%／{TARGET_CRATE_PCT}% 目標。")
    return "\n".join(out) + "\n"
