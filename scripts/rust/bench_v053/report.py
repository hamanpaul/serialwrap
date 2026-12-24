"""報告輸出：JSON（原始輪次＋重算後的列）與 Markdown；輸出前一律檢查判定不變式。"""
from __future__ import annotations

import datetime as _dt
import json
from pathlib import Path
from typing import Any, Iterable

from .judge import (STATUS_VALID, VERDICT_CALIBRATION, VERDICT_INVALID, VERDICTS, Row, check_invariants, fmt_ratio,
                    fmt_value, rejudge, void_of)

SCHEMA = 1
COLUMNS = ("指標", "環境", "基準", "候選", "倍數", "擁有者目標", "本版門檻", "判定")


def build_report(raw: dict[str, Any], rows: list[Row]) -> dict[str, Any]:
    check_invariants(rows)
    return {
        "schema": SCHEMA,
        "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(timespec="seconds"),
        "tool": "bench_v053",
        "meta": raw.get("meta", {}),
        "limits": raw.get("limits", {}),
        "limits_overridden": bool(raw.get("limits_overridden")),
        "calibration": bool(raw.get("calibration")),
        "metrics_sha256": raw.get("metrics_sha256"),
        "metrics_canonical": raw.get("metrics_canonical"),
        "void_reason": void_of(raw),  # 作廢原因必須隨輸出保存；否則讀回重算會把作廢資料變成倍數
        "variants": raw.get("variants", ["host"]),
        "expect": raw.get("expect", []),
        "metrics": raw.get("metrics", []),
        "rows": [r.to_dict() for r in rows],
    }


class MergeError(ValueError):
    """各份原始資料的身分（主機、commit、基準／候選雜湊、限值…）不一致：拒絕合併。"""


def _identity(part: dict[str, Any]) -> dict[str, Any]:
    """一份原始資料的身分：任何一項不同，就不是「同一次、同一份候選」的量測。"""
    meta = part.get("meta") or {}
    art = meta.get("artifacts") or {}

    def hashes(side: str) -> dict[str, Any]:
        return {n: (rec or {}).get("sha256") for n, rec in sorted((art.get(side) or {}).items())}

    return {"主機": (meta.get("host") or {}).get("hostname"), "commit": (meta.get("commit") or {}).get("commit"),
            "基準雜湊": hashes("base"), "候選雜湊": hashes("cand"), "基準標籤": meta.get("base_label"),
            "校準": bool(part.get("calibration")), "限值": dict(part.get("limits") or {})}


def _short(v: Any) -> str:
    text = json.dumps(v, ensure_ascii=False, sort_keys=True)
    return text if len(text) <= 120 else text[:117] + "..."


def merge_raw(parts: Iterable[dict[str, Any]]) -> dict[str, Any]:
    """合併多份原始資料（各子命令分次執行的結果）；同一 (id, variant) 後者覆蓋前者。

    只合併同一次量測的資料：主機、commit、基準與候選的 SHA-256、基準標籤、校準旗標與限值必須一致，否則
    丟 MergeError（不同候選的資料不得歸到另一份候選的身分下）。有身分的資料也不得與沒身分的資料合併。
    某一份被作廢（void_reason）：全部都作廢才整份作廢；否則只有那一份的列各自帶著原因，仍是 INVALID。
    """
    parts = list(parts)
    if parts:
        ref = _identity(parts[0])
        for i, p in enumerate(parts[1:], start=2):
            ident = _identity(p)
            diff = [f"{k}：第 1 份 {_short(ref[k])}，第 {i} 份 {_short(ident[k])}" for k in ref if ident[k] != ref[k]]
            if diff:
                raise MergeError("拒絕合併：各份原始資料的身分不同（" + "；".join(diff)
                                 + "）。不同主機、commit、候選或限值的資料不得併入同一份報告，請分別出報告")
    voids = [void_of(p) for p in parts]
    all_void = bool(parts) and all(voids)
    merged: dict[str, Any] = {"meta": {}, "metrics": [], "expect": [], "variants": [], "limits": {}}
    if all_void:
        merged["void_reason"] = "；".join(dict.fromkeys(v for v in voids if v))
    seen: dict[tuple[str, str], int] = {}
    for p, void in zip(parts, voids):
        meta = p.get("meta", {})
        merged["meta"].update(meta)
        merged["limits"] = p.get("limits") or merged["limits"]
        merged["calibration"] = bool(merged.get("calibration") or p.get("calibration"))
        merged["limits_overridden"] = bool(merged.get("limits_overridden") or p.get("limits_overridden"))
        if p.get("metrics_sha256"):  # 各份用的指標表不同時標成 mixed，重算時一律證據不足
            prev = merged.get("metrics_sha256")
            merged["metrics_sha256"] = p["metrics_sha256"] if prev in (None, p["metrics_sha256"]) else "mixed"
            merged["metrics_canonical"] = bool(merged.get("metrics_canonical", True)) and bool(p.get("metrics_canonical", True))
        for v in p.get("variants", ["host"]):
            if v not in merged["variants"]:
                merged["variants"].append(v)
        for m in p.get("expect", []):
            if m not in merged["expect"]:
                merged["expect"].append(m)
        for m in p.get("metrics", []):
            if void and not all_void:
                m = dict(m, void_reason=void)
            key = (m["id"], m.get("variant", "host"))
            if key in seen:
                merged["metrics"][seen[key]] = m
            else:
                seen[key] = len(merged["metrics"])
                merged["metrics"].append(m)
    _aggregate_meta(merged["meta"], [p.get("meta") or {} for p in parts])
    return merged


def _aggregate_meta(meta: dict[str, Any], metas: list[dict[str, Any]]) -> None:
    """後者覆蓋前者會讓警示旗標被洗掉；這些欄位改成跨份彙總（任一份有警示就有警示）。"""
    if not metas:
        return
    if any(m.get("order_balanced") is False for m in metas):
        meta["order_balanced"] = False
    if any(m.get("commit_changed") for m in metas):
        meta["commit_changed"] = True
    if any((m.get("commit") or {}).get("dirty") for m in metas) and isinstance(meta.get("commit"), dict):
        meta["commit"] = dict(meta["commit"], dirty=True)
    subs = list(dict.fromkeys(x for m in metas for x in (m.get("subcommands") or [])))
    if subs:
        meta["subcommands"] = subs
    rounds = list(dict.fromkeys(m["rounds"] for m in metas if "rounds" in m))
    if len(rounds) > 1:
        meta["rounds"] = rounds
    if any(m.get("collect_logs") for m in metas):
        meta["collect_logs"] = [x for m in metas for x in (m.get("collect_logs") or [])]


def _owner(row: dict[str, Any]) -> str:
    t = row.get("owner_target")
    return "—（守門，無倍數目標）" if t is None else f"{t:g}×"


def _cell_values(row: dict[str, Any]) -> tuple[str, str]:
    if row["status"] != STATUS_VALID:
        return "—", "—"
    return fmt_value(row["base"], row["unit"]), fmt_value(row["cand"], row["unit"])


def render_markdown(report: dict[str, Any]) -> str:
    rows = report["rows"]
    check_invariants(rows)
    meta = report.get("meta", {})
    out: list[str] = ["# 0.5.3 量測台報告", ""]
    if report.get("calibration"):
        out += ["> **校準模式**：基準與候選為同一個檔案，只用來檢查量測台有無系統性偏差，**不是產品判定**。", ""]
    if report.get("void_reason"):
        out += [f"> **整份結果作廢**：{report['void_reason']}。所有列判 INVALID，不輸出倍數。", ""]
    if report.get("limits_overridden"):
        out += ["> 限值已被放寬（僅校準允許）；改用計畫限值重算請執行 `report --plan-limits`。", ""]
    host = meta.get("host", {})
    out += ["## 環境", "",
            f"- 主機：{host.get('hostname', '?')}（{host.get('system', '?')} {host.get('release', '?')}，"
            f"{host.get('cpu_count', '?')} 執行緒）",
            f"- commit：{(meta.get('commit') or {}).get('commit')}（dirty={ (meta.get('commit') or {}).get('dirty')}）"]
    if meta.get("order_balanced") is False:
        out.append(f"- **輪數為奇數**（{meta.get('rounds')} 輪）：基準與候選先跑的次數不同，同一對裡後跑的一側較慢的"
                   "系統性差異無法完全抵銷；產品結論請用偶數輪")
    if meta.get("commit_changed"):
        end = (meta.get("commit_end") or {})
        out.append(f"- **量測期間 commit 變動**：起 `{str((meta.get('commit') or {}).get('commit'))[:12]}`"
                   f"（dirty={(meta.get('commit') or {}).get('dirty')}）→ 訖 `{str(end.get('commit'))[:12]}`"
                   f"（dirty={end.get('dirty')}）；受測執行檔雜湊另行核對，不受影響，但量測台程式碼曾改變")
    for side in ("base", "cand"):
        art = (meta.get("artifacts") or {}).get(side) or {}
        for name, rec in sorted(art.items()):
            out.append(f"- {'基準' if side == 'base' else '候選'} {name}：sha256 `{rec.get('sha256')}`"
                       f"（{'已核對期望值' if rec.get('verified') else '僅記錄，未核對期望值'}）")
    lim = report.get("limits", {})
    out += [f"- 限值：load ≤{lim.get('load_max')}、基準各輪差距 ≤{(lim.get('baseline_spread_max') or 0) * 100:g}%、"
            f"行程數差 ≤{(lim.get('proc_diff_max') or 0) * 100:g}%、至少 {lim.get('min_rounds')} 輪", ""]
    counts = {v: sum(1 for r in rows if r["verdict"] == v) for v in VERDICTS}
    out += ["## 判定摘要", "", "| " + " | ".join(v for v in VERDICTS if counts[v]) + " |",
            "|" + "|".join("---" for v in VERDICTS if counts[v]) + "|",
            "| " + " | ".join(str(counts[v]) for v in VERDICTS if counts[v]) + " |", ""]
    out += ["## 量測結果", "", "| " + " | ".join(COLUMNS) + " |", "|" + "|".join("---" for _ in COLUMNS) + "|"]
    for r in rows:
        b, c = _cell_values(r)
        ratio = fmt_ratio(r["ratio"]) if r["verdict"] != VERDICT_INVALID else "—"
        out.append("| " + " | ".join([r["title"] + f"（`{r['id']}`）", r["variant"], b, c, ratio, _owner(r),
                                      r["threshold_text"], r["verdict"]]) + " |")
    if report.get("calibration"):
        cal_rows = [r for r in rows if r["verdict"] == VERDICT_CALIBRATION and r.get("calibration")]
        ok = [r for r in cal_rows if r["calibration"].get("bias_ok") is True]
        bad = [r for r in cal_rows if r["calibration"].get("bias_ok") is False]
        na = [r for r in cal_rows if r["calibration"].get("bias_ok") is None]
        tol = (cal_rows[0]["calibration"].get("tolerance") if cal_rows else 0.1) or 0.1
        out += ["", "## 校準偏差", "",
                f"倍數與 1.0 的差在 ±{tol * 100:g}% 內 {len(ok)} 列、超出 {len(bad)} 列、不適用 {len(na)} 列（跨格式列）。"]
        out += [f"- 超出：`{r['id']}`（{r['variant']}）倍數 {fmt_ratio(r['ratio'])}" for r in bad]
    notes = [r for r in rows if r["reasons"] or r.get("note")]
    if notes:
        out += ["", "## 判定備註", ""]
        for r in notes:
            text = "；".join(r["reasons"] + ([r["note"]] if r.get("note") else []))
            out.append(f"- `{r['id']}`（{r['variant']}）{r['verdict']}：{text}")
    out += ["", "## 規則", "",
            "- 基準為 0.5.2 release，與候選同機交錯量測，至少 3 輪取中位數。",
            "- 倍數＝基準中位數 ÷ 候選中位數，只截尾不進位；INVALID、證據不足的列不輸出倍數。",
            "- 達標＝倍數達擁有者目標**且**滿足本版門檻；未達擁有者目標的列不會標達標。", ""]
    return "\n".join(out)


def write_report(outdir: Path | str, stem: str, report: dict[str, Any]) -> tuple[Path, Path]:
    check_invariants(report["rows"])
    d = Path(outdir)
    d.mkdir(parents=True, exist_ok=True)
    jp, mp = d / f"{stem}.json", d / f"{stem}.md"
    jp.write_text(json.dumps(report, ensure_ascii=False, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    mp.write_text(render_markdown(report), encoding="utf-8")
    return jp, mp


def rebuild(path_or_raw: Path | str | dict[str, Any], specs: Any = None, limits: Any = None) -> dict[str, Any]:
    raw = json.loads(Path(path_or_raw).read_text(encoding="utf-8")) if not isinstance(path_or_raw, dict) else path_or_raw
    return build_report(raw, rejudge(raw, specs, limits=limits))
