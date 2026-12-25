#!/usr/bin/env python3
"""產生 `crates/sw-proto/tests/regex_engine_fallback.rs` 的期望值（v053 R4）。

每個案例都由確定性的輸入（SplitMix64）與 CPython `re` 的 `finditer` 結果組成：比對數量、`(start, end)` 的雜湊、
前三筆區間。同一份期望值在三種建置下都必須成立：起點版本（所有引擎）、本項的 PikeVM 版（CLI）、本項的 lazy DFA 版（daemon），
也就是 lazy DFA 放棄或反覆清快取時退回 PikeVM 不得讓結果不同。

用法：`python3 -I -B scripts/rust/goldens/gen_regex_engine_fallback.py --write crates/sw-proto/tests/regex_engine_fallback.rs`
（只改寫檔內 BEGIN／END GENERATED CASES 之間的內容）；不帶 `--write` 則印到標準輸出。
需要 CPython 3.12（`re` 的 Unicode 版本影響 `\\w`／`\\d`；本檔案的字母表只用常見字元）。
"""
from __future__ import annotations

import re

MASK = (1 << 64) - 1


def splitmix(seed: int):
    state = seed & MASK
    while True:
        state = (state + 0x9E3779B97F4A7C15) & MASK
        z = state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        yield z ^ (z >> 31)


def text(alphabet: str, n: int, seed: int) -> str:
    gen = splitmix(seed)
    return "".join(alphabet[next(gen) % len(alphabet)] for _ in range(n))


def span(lo: str, hi: str) -> str:
    return "".join(chr(c) for c in range(ord(lo), ord(hi) + 1))


# 多文字系統：拉丁、西里爾、希臘、CJK、阿拉伯、泰、天城文、各式數字、空白與標點（約 12%）
MULTI = (span("a", "z") + span("A", "Z") + span("а", "я") + span("α", "ω") + "你好世界連線逾時錯誤測試日本語"
         + span("ا", "ي") + span("ก", "ฮ") + span("अ", "ह") + "0123456789" + span("٠", "٩") + "_é ü ñ ß"
         + " " * 18 + "." * 8 + "\n" * 4)
FOLD = "σΣςαΑβΒγΓжЖяЯдДnNkK ,"

# 輸入長度：(dev profile 的測試用，release 用)。`cargo test` 預設是 opt-level 0，PikeVM 掃大型 Unicode 類別很慢，
# 所以 debug 與 release 各用一組長度；較短的輸入是較長輸入的前綴（同一個 SplitMix64 序列）。
LENGTHS = {"ab": (40_000, 250_000), "multi": (6_000, 150_000), "fold": (8_000, 80_000)}
SEEDS = {"ab": 11, "multi": 22, "fold": 33}
ALPHABETS = {"ab": "ab", "multi": MULTI, "fold": FOLD}

# (名稱, 輸入, pattern, 旗標位元, 說明)
CASES = [
    ("exp_state_match", "ab", r"a[ab]{15}b{11}", 0, "狀態集合爆量：lazy DFA 反覆清快取"),
    ("exp_state_nomatch", "ab", r"a[ab]{15}c", 0, "同上，整份輸入掃完都不命中"),
    ("uni_class_digit", "multi", r"\w{14}\d\d", 0, "大型 Unicode 類別的定長重複"),
    ("uni_class_cjk", "multi", r"[\u4e00-\u9fff]\w{8}\s\d", 0, "CJK 起頭"),
    ("uni_class_nomatch", "multi", r"\w{40}\s\d{3}!", 0, "不命中、整份掃完"),
    ("fold_ignorecase", "fold", r"(?i)σ\w{8}ж", 2, "IGNORECASE 與西里爾、希臘字母"),
    ("fold_class", "fold", r"(?i)[α-ω]{6}я", 2, "IGNORECASE 字元類別"),
    ("fancy_backref", "ab", r"(\w)\1{11,}", 0, "反向參照（fancy-regex 自己的回溯）"),
    ("fancy_lookahead", "multi", r"\w{14}(?=\d{2})", 0, "lookahead"),
    ("fancy_lookbehind", "multi", r"(?<=\d)\w{10}(?!\w)", 0, "lookbehind＋負向 lookahead"),
]


def run(pattern: str, flags: int, hay: str):
    rx = re.compile(pattern, re.IGNORECASE if flags & 2 else 0)
    spans = [(m.start(), m.end()) for m in rx.finditer(hay)]
    digest = 0
    for s, e in spans:
        digest = (digest + s * 1_000_003 + e) & MASK
    return len(spans), digest, spans[:3]


def expect(scale: int, key: str, pattern: str, flags: int) -> str:
    hay = text(ALPHABETS[key], LENGTHS[key][scale], SEEDS[key])
    count, digest, first = run(pattern, flags, hay)
    spans = ", ".join(f"({s}, {e})" for s, e in first)
    return f"Expect {{ count: {count}, digest: {digest}, first: &[{spans}] }}"


def render() -> str:
    lines = []
    for name, key, pattern, flags, note in CASES:
        lines.append(f"    // {note}")
        lines.append(f'    Case {{ name: "{name}", text: "{key}", pattern: r#"{pattern}"#, flags: {flags},')
        lines.append(f"        small: {expect(0, key, pattern, flags)},")
        lines.append(f"        large: {expect(1, key, pattern, flags)} }},")
    return "const CASES: &[Case] = &[\n" + "\n".join(lines) + "\n];\n"


BEGIN, END = "// BEGIN GENERATED CASES\n", "// END GENERATED CASES\n"


def main() -> None:
    import argparse
    import pathlib

    ap = argparse.ArgumentParser()
    ap.add_argument("--write", type=pathlib.Path, help="把結果寫進測試檔的 BEGIN／END GENERATED CASES 之間")
    args = ap.parse_args()
    body = render()
    if args.write is None:
        print(body, end="")
        return
    src = args.write.read_text(encoding="utf-8")
    head, rest = src.split(BEGIN, 1)
    _, tail = rest.split(END, 1)
    args.write.write_text(head + BEGIN + body + END + tail, encoding="utf-8")


if __name__ == "__main__":
    main()
