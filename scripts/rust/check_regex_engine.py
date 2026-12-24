#!/usr/bin/env python3
"""正式 bundle 執行檔的 regex 引擎核對器（v053 裁決「執行檔瘦身」R2／R3；Windows／Linux 共用）。

cargo 會合併同一次建置的 feature，所以 daemon（lazy DFA＋字面前置過濾＋PikeVM）與 CLI（只留 PikeVM）必須分開建置。
本檢查器在建包時確認兩支執行檔各自的引擎沒有被合併：

1. **內嵌標記**：`sw_proto::regex_engine` 把 `SW-REGEX-ENGINE=<引擎>;` 編進執行檔，daemon 必須是 `lazy-dfa+perf+pikevm`，
   CLI 必須是 `pikevm`；沒有標記、標記不只一種、或與角色不符一律拒收。
2. **結構證據**：標記是自述；另掃執行檔內 regex-automata 各引擎原始碼的 panic 位置字串（剝除符號後仍在）。
   CLI 不得含 lazy DFA、完整 DFA、backtrack 引擎與字面前置過濾（aho-corasick），
   daemon 必須含 lazy DFA 與字面前置過濾（aho-corasick），且不得含完整 DFA、backtrack 引擎。
   這一道抓得到「標記跟著 sw-proto 的 feature 走，但引擎從別條相依路徑被帶回來」的情況。

R6 停損的順序：先加回 `perf`（字面前置過濾，已加回 daemon），再不行才加回完整 DFA；
每一步只改下方 `EXPECTED`、`ENGINE_SOURCES`、`REQUIRED`、`FORBIDDEN` 四張表與 sw-proto 的標記。
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys

MARKER_PATTERN = re.compile(rb"SW-REGEX-ENGINE=([A-Za-z0-9+_-]*);")
ROLE_BY_NAME = {
    "serialwrapd": "daemon",
    "serialwrapd.exe": "daemon",
    "serialwrap": "cli",
    "serialwrap.exe": "cli",
}
# 角色 → 內嵌標記的值。
EXPECTED = {"daemon": "lazy-dfa+perf+pikevm", "cli": "pikevm"}
# 引擎 → regex-automata 原始碼路徑（panic 位置字串，以 crate 目錄名開頭，不含 CARGO_HOME 前綴）。
# 路徑分隔符 `[/\\]`：Linux（含交叉編譯）嵌入 `/`，原生 Windows 的 rustc 嵌入 `\`；只認 `/` 會讓合法的原生 daemon 被誤擋、
# 帶了禁止引擎的原生 CLI 反而放行（V053-14473df-1）。
SEP = rb"[/\\]"
ENGINE_SOURCES = {
    "lazy-dfa": re.compile(rb"regex-automata-[0-9][0-9A-Za-z.+-]*" + SEP + rb"src" + SEP + rb"hybrid" + SEP),
    "full-dfa": re.compile(rb"regex-automata-[0-9][0-9A-Za-z.+-]*" + SEP + rb"src" + SEP + rb"dfa" + SEP),
    "backtrack": re.compile(rb"regex-automata-[0-9][0-9A-Za-z.+-]*" + SEP + rb"src" + SEP + rb"nfa" + SEP + rb"thompson" + SEP + rb"backtrack\.rs"),
    # perf-literal：regex-automata 以 aho-corasick（多字面）與 memchr（單字面）做前置過濾。證據只看 aho-corasick：
    # Rust 標準函式庫自帶一份 memchr（backtrace 的 object 相依，路徑形如 .../memchr-2.7.6/src/lib.rs），
    # 帶除錯資訊的 cargo 原檔裡每支執行檔都有，不能當作 perf 的證據；aho-corasick 在本專案只由 regex-automata 的 perf 帶進來。
    "literal-prefilter": re.compile(rb"aho-corasick-[0-9][0-9A-Za-z.+-]*" + SEP + rb"src" + SEP),
}
REQUIRED = {"daemon": frozenset({"lazy-dfa", "literal-prefilter"}), "cli": frozenset()}
FORBIDDEN = {
    "daemon": frozenset({"full-dfa", "backtrack"}),
    "cli": frozenset({"lazy-dfa", "full-dfa", "backtrack", "literal-prefilter"}),
}


def role_of(path: pathlib.Path, role: str | None = None) -> str:
    if role is not None:
        if role not in EXPECTED:
            raise ValueError(f"未知角色 {role!r}；只接受 {sorted(EXPECTED)}")
        return role
    try:
        return ROLE_BY_NAME[path.name]
    except KeyError:
        raise ValueError(f"無法由檔名 {path.name!r} 判斷角色；請以 --role 指定") from None


def inspect_bytes(data: bytes, role: str) -> list[str]:
    """回傳違規描述；空串列代表通過。"""
    problems: list[str] = []
    values = sorted({match.group(1).decode("ascii") for match in MARKER_PATTERN.finditer(data)})
    expected = EXPECTED[role]
    if not values:
        problems.append(f"沒有 regex 引擎標記（期望 SW-REGEX-ENGINE={expected};）")
    elif values != [expected]:
        problems.append(f"regex 引擎標記為 {'、'.join(values)}，{role} 必須是 {expected}")
    present = {name for name, pattern in ENGINE_SOURCES.items() if pattern.search(data)}
    for name in sorted(REQUIRED[role] - present):
        problems.append(f"{role} 缺少 {name} 引擎的程式碼")
    for name in sorted(FORBIDDEN[role] & present):
        problems.append(f"{role} 含不該有的 {name} 引擎程式碼（引擎被合併，須分開建置）")
    return problems


def inspect_binary(path: pathlib.Path, role: str | None = None) -> list[str]:
    return inspect_bytes(path.read_bytes(), role_of(path, role))


def _utf8_stdio() -> None:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")


def main(argv: list[str] | None = None) -> int:
    _utf8_stdio()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", action="append", required=True, type=pathlib.Path,
                        help="待核對的執行檔（可重複）；角色由檔名判斷")
    parser.add_argument("--role", choices=sorted(EXPECTED), help="覆寫角色（檔名不是 serialwrap／serialwrapd 時使用）")
    args = parser.parse_args(argv)

    errors: list[str] = []
    for path in args.binary:
        try:
            problems = inspect_binary(path, args.role)
        except (OSError, ValueError) as exc:
            errors.append(f"{path.as_posix()}: {exc}")
            continue
        errors.extend(f"{path.as_posix()}: {problem}" for problem in problems)

    if errors:
        for error in errors:
            print(f"check_regex_engine.py: {error}", file=sys.stderr)
        return 1
    print(f"regex 引擎核對通過：{len(args.binary)} 個執行檔")
    return 0


if __name__ == "__main__":
    sys.exit(main())
