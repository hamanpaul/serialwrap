"""K5：未覆蓋行清單（逐檔、逐函式、行號），依優先路徑分組，隨版本與 workflow 產物公開。

優先補測的路徑（K5）依檔案路徑分組，分組表就是下方的 `GROUPS`（依序比對，第一個命中者為準，其餘歸「其他」）：
命令送出、登入與帳密、WAL、交接。清單同時列出「未覆蓋且未豁免（uncovered）」與「未覆蓋但已登記豁免（exempt）」
兩種未命中產品行，逐行標出豁免狀態與理由，並另列「待補測、未豁免」小計而不取代未覆蓋總數；
另記錄各平台 manifest 的受測 commit SHA（缺平台或不一致時不捏造共同 SHA）。已覆蓋與結構扣除的測試碼不列。
"""

from __future__ import annotations

import json
import re
from pathlib import Path

from .judge import LineRow, Verdict, _pct, is_valid_sha40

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
    """由判定結果組出清單；同時含 `uncovered`（待補測、未豁免）與 `exempt`（未命中但已登記理由）兩種未覆蓋行。"""
    per_file: dict[str, dict[str, list[LineRow]]] = {}
    for r in v.rows:
        if r.status in ("uncovered", "exempt"):
            per_file.setdefault(r.file, {}).setdefault(r.function, []).append(r)
    groups: dict[str, list[dict]] = {name: [] for name, _ in GROUPS}
    groups[OTHER] = []
    for rel, fns in per_file.items():
        funcs = []
        for fn, rows in fns.items():
            ordered = sorted(rows, key=lambda r: r.line)
            lns = [r.line for r in ordered]
            exempt_n = sum(1 for r in ordered if r.status == "exempt")
            unexempt_n = len(ordered) - exempt_n
            funcs.append(
                {
                    "function": fn,
                    "uncovered": len(ordered),
                    "unexempt": unexempt_n,
                    "exempt": exempt_n,
                    "lines": lns,
                    "ranges": _ranges(lns),
                    "entries": [
                        {"line": r.line, "status": r.status, "exempt": r.status == "exempt", "reason": r.note}
                        for r in ordered
                    ],
                }
            )
        funcs.sort(key=lambda f: (-f["uncovered"], f["lines"][0]))
        groups[classify(rel)].append(
            {
                "file": rel,
                "crate": rel.split("/")[1],
                "uncovered": sum(f["uncovered"] for f in funcs),
                "unexempt": sum(f["unexempt"] for f in funcs),
                "exempt": sum(f["exempt"] for f in funcs),
                "functions": funcs,
            }
        )
    out_groups = []
    for name in [g for g, _ in GROUPS] + [OTHER]:
        files = sorted(groups[name], key=lambda f: (-f["uncovered"], f["file"]))
        out_groups.append(
            {
                "name": name,
                "uncovered": sum(f["uncovered"] for f in files),
                "unexempt": sum(f["unexempt"] for f in files),
                "exempt": sum(f["exempt"] for f in files),
                "files": files,
            }
        )
    return {
        "schema": 1,
        "status": v.status,
        "commit": v.commit,
        "commits": dict(v.platform_commits),
        "present_platforms": v.present,
        "missing_platforms": v.missing,
        "totals": {
            "denominator": v.total.denominator,
            "covered": v.total.covered,
            "uncovered": v.total.uncovered,
            "unexempt": v.total.net,
            "exempt": v.total.exempt,
        },
        "groups": out_groups,
        "denominator_gap": {
            "blind_functions": [{"file": f, "function": n, "start": a, "end": b} for f, n, a, b in v.blind],
            "not_test_fakes_sites": [{"file": f, "start": a, "end": b} for f, a, b in v.not_fakes],
        },
        "grouping_rules": {name: list(pats) for name, pats in GROUPS},
    }


def _fmt_commit(c: str) -> str:
    return f"`{c}`" if c else "（空）"


def _commit_line(data: dict) -> str:
    commits: dict[str, str] = data.get("commits") or {}
    common = data.get("commit")
    if common:
        return f"- 受測 commit：`{common}`（" + "；".join(f"{k}={_fmt_commit(c)}" for k, c in sorted(commits.items())) + "）"
    if not commits:
        return "- 受測 commit：（無）"
    detail = "；".join(f"{k}={_fmt_commit(c)}" for k, c in sorted(commits.items()))
    miss = data.get("missing_platforms") or []
    miss_suffix = f"；未量：{', '.join(miss)}" if miss else ""
    if any(not is_valid_sha40(c) for c in commits.values()):
        return f"- 受測 commit：commit 無效或缺失（{detail}{miss_suffix}）"
    if len(set(commits.values())) > 1:
        return f"- 受測 commit：各平台不一致（{detail}{miss_suffix}）"
    if miss:
        return f"- 受測 commit：缺平台未確認共同版本（{detail}{miss_suffix}）"
    return f"- 受測 commit：未確認共同版本（{detail}）"


def render_md(data: dict) -> str:
    t = data["totals"]
    lines = [
        "# 未覆蓋行清單（K5）",
        "",
        f"- 判定：{data['status']}；平台：{', '.join(data['present_platforms']) or '無'}；未量：{', '.join(data['missing_platforms']) or '無'}",
        _commit_line(data),
        f"- 總行數 {t['denominator']}，覆蓋 {t['covered']}（{_pct(t['covered'], t['denominator'])}），"
        f"未覆蓋 {t['uncovered']}（待補測、未豁免 {t['unexempt']}；已登記豁免 {t['exempt']}）",
        "- 優先補測：命令送出、登入與帳密、WAL、交接；分組依檔案路徑（規則見 `scripts/rust/coverage_v053/k5.py` 的 `GROUPS`）",
        "",
    ]
    for g in data["groups"]:
        lines += [f"## {g['name']}（未覆蓋 {g['uncovered']} 行；待補測、未豁免 {g['unexempt']}，已登記豁免 {g['exempt']}）", ""]
        if not g["files"]:
            lines += ["（無）", ""]
            continue
        for f in g["files"]:
            lines.append(f"### `{f['file']}`（未覆蓋 {f['uncovered']} 行；待補測、未豁免 {f['unexempt']}，已登記豁免 {f['exempt']}）")
            lines.append("")
            for fn in f["functions"]:
                if fn["exempt"] == 0:
                    lines.append(f"- `{fn['function']}`：{fn['uncovered']} 行；行號 {', '.join(fn['ranges'])}")
                else:
                    lines.append(
                        f"- `{fn['function']}`：未覆蓋 {fn['uncovered']} 行（待補測、未豁免 {fn['unexempt']}，已登記豁免 {fn['exempt']}）；"
                        f"行號 {', '.join(fn['ranges'])}"
                    )
                    unex_lns = [e["line"] for e in fn["entries"] if not e["exempt"]]
                    if unex_lns:
                        lines.append(f"  - 待補測、未豁免：{', '.join(_ranges(unex_lns))}")
                    for e in fn["entries"]:
                        if e["exempt"]:
                            lines.append(f"  - 第 {e['line']} 行：已登記豁免（{e['reason']}）")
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
