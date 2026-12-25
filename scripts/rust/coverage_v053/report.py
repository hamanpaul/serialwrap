"""報告檔：report.json（每檔、每 crate、未覆蓋區塊）、lines.tsv（逐行狀態與扣除理由）、report.md（供補測試的人閱讀）。"""

from __future__ import annotations

import json
from pathlib import Path

from . import k5
from .judge import Verdict, _pct


def write_report(v: Verdict, out_dir: Path) -> list[Path]:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    data = {
        "mode": v.mode,
        "status": v.status,
        "commit": v.commit,
        "commits": dict(v.platform_commits),
        "present_platforms": v.present,
        "missing_platforms": v.missing,
        "provisional": v.provisional,
        "partial_crates": v.partial_crates,
        "numbers": {
            "denominator": v.total.denominator,
            "covered": v.total.covered,
            "uncovered": v.total.uncovered,
            "exempt": v.total.exempt,
            "net_uncovered": v.total.net,
            "raw_percent": _pct(v.total.covered, v.total.denominator),
            "net_percent": _pct(v.total.covered + v.total.exempt, v.total.denominator),
            "exempt_cap": v.exempt_cap,
        },
        "platforms": {n: {"covered": a, "denominator": b} for n, (a, b) in v.platform_counts.items()},
        "crates": {
            c: {
                "denominator": cc.denominator,
                "covered": cc.covered,
                "uncovered": cc.uncovered,
                "exempt": cc.exempt,
                "net_uncovered": cc.net,
            }
            for c, cc in v.crates.items()
        },
        "files": sorted(
            (
                {"file": f, "crate": f.split("/")[1], "denominator": c.denominator, "covered": c.covered, "uncovered": c.uncovered, "exempt": c.exempt}
                for f, c in v.files.items()
            ),
            key=lambda d: (-d["uncovered"], d["file"]),
        ),
        "uncovered_blocks": [
            {"file": b.file, "crate": b.file.split("/")[1], "start": b.start, "end": b.end, "lines": b.lines, "function": b.function, "first_line": b.first}
            for b in v.blocks
        ],
        "evidence_problems": v.evidence,
        "exemption_problems": v.exemption_problems,
        "blind_functions": [{"file": f, "function": n, "start": a, "end": b} for f, n, a, b in v.blind],
        "not_test_fakes_sites": [{"file": f, "start": a, "end": b} for f, a, b in v.not_fakes],
        "ratchet": {"status": v.ratchet_status, "basis": v.basis, "crates": v.ratchet, "problems": v.ratchet_problems},
    }
    p_json = out_dir / "report.json"
    p_json.write_text(json.dumps(data, ensure_ascii=False, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    p_tsv = out_dir / "lines.tsv"
    with p_tsv.open("w", encoding="utf-8") as f:
        for r in v.rows:
            cnts = ";".join(f"{k}={c}" for k, c in sorted(r.counts.items()))
            note = r.note.replace("\t", " ").replace("\n", " ")
            f.write(f"{r.file}\t{r.line}\t{r.status}\t{cnts}\t{r.function}\t{note}\n")
    p_md = out_dir / "report.md"
    lines = [f"# 覆蓋率報告（{v.mode}）", "", f"- 判定：{v.status}；平台：{', '.join(v.present) or '無'}；未量：{', '.join(v.missing) or '無'}", ""]
    lines += ["## 各 crate", "", "| crate | 分母 | 覆蓋 | 未覆蓋 | 豁免 | 淨未覆蓋 |", "|---|---|---|---|---|---|"]
    for c, cc in v.crates.items():
        lines.append(f"| {c} | {cc.denominator} | {cc.covered} | {cc.uncovered} | {cc.exempt} | {cc.net} |")
    lines += ["", "## 未覆蓋最多的檔案（前 40）", "", "| 檔案 | 未覆蓋／分母 |", "|---|---|"]
    for d in data["files"][:40]:
        if d["uncovered"]:
            lines.append(f"| {d['file']} | {d['uncovered']}／{d['denominator']} |")
    lines += ["", "## 未覆蓋區塊（依檔案、行號；最多列 400 個）", ""]
    for b in v.blocks[:400]:
        lines.append(f"- `{b.file}:{b.start}-{b.end}`（{b.lines} 行）`{b.function}`：{b.first[:80]}")
    p_md.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return [p_json, p_tsv, p_md, *k5.write(v, out_dir)]
