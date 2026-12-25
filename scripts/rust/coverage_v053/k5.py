"""K5：未覆蓋行清單（逐檔、逐函式、行號），依優先路徑分組，隨版本與 workflow 產物公開。

優先補測的路徑（K5）依檔案路徑分組，分組表就是下方的 `GROUPS`（依序比對，第一個命中者為準，其餘歸「其他」）：
命令送出、登入與帳密、WAL、交接。清單只列「未覆蓋且未登記豁免」的產品行；已覆蓋、已豁免與被結構扣除的測試碼不列。
"""

from __future__ import annotations

import json
import re
from pathlib import Path

from .judge import Verdict, _pct

# （分組名稱, 路徑規則）：規則以 `crates/<crate>/src/` 之後的相對路徑比對
GROUPS: tuple[tuple[str, tuple[str, ...]], ...] = (
    (
        "命令送出",
        (
            r"sw-core/src/(arbiter|admission|op_runner|tx_writer|uart_bridge|command_completion|deferred|actor|quiet_gate|line_quiet|transport_stall)\.rs",
            r"sw-core/src/human_console/human_tx\.rs",
            r"sw-cli/src/commands/rpc_cmds\.rs",
            r"sw-pal/src/serial(/|\.rs)",
        ),
    ),
    (
        "登入與帳密",
        (r"sw-core/src/(login_fsm|login_run|login_wait|session_auth|reprobe|template_patterns)\.rs",),
    ),
    (
        "WAL",
        (
            r"sw-core/src/wal(/|\.rs)",
            r"sw-pal/src/wal_fs(/|\.rs)",
            r"sw-proto/src/wal_types\.rs",
        ),
    ),
    (
        "交接",
        (
            r"sw-core/src/(custody|drain|recover|rescue)\.rs",
            r"sw-core/src/flash_endpoint(/|\.rs)",
            r"sw-core/src/session_core/(flash|lease_p6)\.rs",
            r"sw-cli/src/legacy_handoff\.rs",
        ),
    ),
)
OTHER = "其他"
_COMPILED = tuple((name, tuple(re.compile(r"^crates/" + p) for p in pats)) for name, pats in GROUPS)


def classify(rel: str) -> str:
    for name, pats in _COMPILED:
        if any(p.match(rel) for p in pats):
            return name
    return OTHER


def _ranges(lines: list[int]) -> list[str]:
    out: list[str] = []
    start = prev = None
    for ln in sorted(lines):
        if start is None:
            start = prev = ln
        elif ln == prev + 1:
            prev = ln
        else:
            out.append(f"{start}" if start == prev else f"{start}-{prev}")
            start = prev = ln
    if start is not None:
        out.append(f"{start}" if start == prev else f"{start}-{prev}")
    return out


def build(v: Verdict) -> dict:
    """由判定結果組出清單；只含 status 為 uncovered 的行。"""
    per_file: dict[str, dict[str, list[int]]] = {}
    for r in v.rows:
        if r.status == "uncovered":
            per_file.setdefault(r.file, {}).setdefault(r.function, []).append(r.line)
    groups: dict[str, list[dict]] = {name: [] for name, _ in GROUPS}
    groups[OTHER] = []
    for rel, fns in per_file.items():
        funcs = [
            {"function": fn, "uncovered": len(lns), "lines": sorted(lns), "ranges": _ranges(lns)}
            for fn, lns in fns.items()
        ]
        funcs.sort(key=lambda f: (-f["uncovered"], f["lines"][0]))
        groups[classify(rel)].append(
            {"file": rel, "crate": rel.split("/")[1], "uncovered": sum(f["uncovered"] for f in funcs), "functions": funcs}
        )
    out_groups = []
    for name in [g for g, _ in GROUPS] + [OTHER]:
        files = sorted(groups[name], key=lambda f: (-f["uncovered"], f["file"]))
        out_groups.append({"name": name, "uncovered": sum(f["uncovered"] for f in files), "files": files})
    return {
        "schema": 1,
        "status": v.status,
        "present_platforms": v.present,
        "missing_platforms": v.missing,
        "totals": {
            "denominator": v.total.denominator,
            "covered": v.total.covered,
            "uncovered": sum(g["uncovered"] for g in out_groups),
        },
        "groups": out_groups,
        "denominator_gap": {
            "blind_functions": [{"file": f, "function": n, "start": a, "end": b} for f, n, a, b in v.blind],
            "not_test_fakes_sites": [{"file": f, "start": a, "end": b} for f, a, b in v.not_fakes],
        },
        "grouping_rules": {name: list(pats) for name, pats in GROUPS},
    }


def render_md(data: dict) -> str:
    t = data["totals"]
    lines = [
        "# 未覆蓋行清單（K5）",
        "",
        f"- 判定：{data['status']}；平台：{', '.join(data['present_platforms']) or '無'}；未量：{', '.join(data['missing_platforms']) or '無'}",
        f"- 總行數 {t['denominator']}，覆蓋 {t['covered']}（{_pct(t['covered'], t['denominator'])}），未覆蓋 {t['uncovered']}（未登記豁免者）",
        "- 優先補測：命令送出、登入與帳密、WAL、交接；分組依檔案路徑（規則見 `scripts/rust/coverage_v053/k5.py` 的 `GROUPS`）",
        "",
    ]
    for g in data["groups"]:
        lines += [f"## {g['name']}（未覆蓋 {g['uncovered']} 行）", ""]
        if not g["files"]:
            lines += ["（無）", ""]
            continue
        for f in g["files"]:
            lines.append(f"### `{f['file']}`（未覆蓋 {f['uncovered']} 行）")
            lines.append("")
            for fn in f["functions"]:
                lines.append(f"- `{fn['function']}`：{fn['uncovered']} 行；行號 {', '.join(fn['ranges'])}")
            lines.append("")
    gap = data["denominator_gap"]
    if gap["blind_functions"] or gap["not_test_fakes_sites"]:
        lines += ["## 未納入分母的區段（不在 --all-features coverage map 內，具名列出供追蹤）", ""]
        lines += [f"- 盲區函式 `{b['file']}:{b['start']}-{b['end']}` `{b['function']}`" for b in gap["blind_functions"]]
        lines += [f"- cfg(not(test-fakes)) 產品碼 `{s['file']}:{s['start']}-{s['end']}`" for s in gap["not_test_fakes_sites"]]
        lines.append("")
    return "\n".join(lines)


def write(v: Verdict, out_dir: Path) -> list[Path]:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    data = build(v)
    p_json = out_dir / "k5-uncovered.json"
    p_json.write_text(json.dumps(data, ensure_ascii=False, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    p_md = out_dir / "k5-uncovered.md"
    p_md.write_text(render_md(data), encoding="utf-8")
    return [p_json, p_md]
