"""Rust 原始碼的結構掃描（K1：以程式結構判定測試碼，不以檔名清單挑選）。

做三件事：
1. 詞法掃描（略過註解、字串、字元、raw string、生命週期），建立括號配對。
2. 找出所有屬性；`cfg` 述詞以三值邏輯（真／假／未知）求值，在「test＝假、test-fakes 特性＝假」下確定為假者即測試碼
   （不論 unix／windows 為何）。`#[test]`、`#[bench]`、`#[…::test]` 視同 `cfg(test)`。屬性所附掛的語法節點以括號平衡決定範圍
   （項目、`let`、區塊／if／match 陳述式、match 分支、欄位、參數都有對應規則），無法判定時回報錯誤，不靜默猜測。
3. 模組樹：從每個 crate 的 lib／bin 根（含 Cargo.toml 的 `[[bin]]`，`required-features` 含 test-fakes 者整棵扣除）沿 `mod x;`
   往下走；被扣除的宣告所引入的檔案整檔扣除。
4. 平台：把 `unix`／`windows`／`target_os`／`target_family` 代入各平台的值再求值，得知「哪個平台一定不會編譯」哪些模組與函式，
   供逐平台的缺檔檢查使用。

扣除以行為單位，但只扣「整行的 token 都落在扣除區段內」的行：同一行還有產品敘述時整行保留。

另提供「所在函式」（供豁免登記）與 `cfg(not(feature = "test-fakes"))` 區段清單（--all-features 量測編不到的產品碼，不得無聲消失）。
"""

from __future__ import annotations

import hashlib
import re
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_CRATES = ("sw-proto", "sw-pal", "sw-cli", "sw-daemon", "sw-core")
TEST_FEATURE = "test-fakes"
# 量測平台 → `target_family`（`unix`／`windows` 原子述詞）；平台名稱即 `target_os` 的值
PLATFORM_FAMILY = {"linux": "unix", "windows": "windows"}

# ---------------------------------------------------------------------------------------
# 詞法
# ---------------------------------------------------------------------------------------
_TOKEN = re.compile(
    r"""
    (?P<ws>\s+)
   |(?P<lc>//[^\n]*)
   |(?P<bc>/\*)
   |(?P<rstr>(?:br|cr|r)\#*")
   |(?P<str>(?:b|c)?"(?:[^"\\]+|\\.)*")
   |(?P<chr>b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')
   |(?P<lt>'[A-Za-z_]\w*)
   |(?P<rid>r\#[A-Za-z_]\w*)
   |(?P<id>[A-Za-z_]\w*)
   |(?P<num>\d(?:\w|\.(?=\d))*)
   |(?P<p>::|->|=>|\.\.=|\.\.\.|\.\.|==|!=|<=|>=|&&|\|\||[-+*/%^&|]=|[^\s\w])
    """,
    re.X | re.S,
)

ID, LT, NUM, STR, PUNCT = "id", "lt", "num", "str", "p"
_OPEN = {"(": ")", "[": "]", "{": "}"}
_CLOSE = {")", "]", "}"}


@dataclass
class Tokens:
    kind: list[str] = field(default_factory=list)
    text: list[str] = field(default_factory=list)
    line: list[int] = field(default_factory=list)  # 起始行（1 起算）
    end: list[int] = field(default_factory=list)  # 結束行
    match: dict[int, int] = field(default_factory=dict)  # 開括號索引 → 閉括號索引（雙向）
    errors: list[str] = field(default_factory=list)

    def __len__(self) -> int:
        return len(self.kind)


def tokenize(src: str) -> Tokens:
    toks = Tokens()
    pos, line, n = 0, 1, len(src)
    kind, text, lines, ends = toks.kind, toks.text, toks.line, toks.end
    while pos < n:
        m = _TOKEN.match(src, pos)
        if m is None:
            toks.errors.append(f"第 {line} 行：無法辨識的字元 {src[pos]!r}")
            pos += 1
            continue
        g = m.lastgroup
        s, e = m.start(), m.end()
        if g == "ws" or g == "lc":
            line += src.count("\n", s, e)
            pos = e
            continue
        if g == "bc":
            depth, p = 1, e
            while depth and p < n:
                a, b = src.find("/*", p), src.find("*/", p)
                if b < 0:
                    p = n
                    break
                if 0 <= a < b:
                    depth += 1
                    p = a + 2
                else:
                    depth -= 1
                    p = b + 2
            if depth:
                toks.errors.append(f"第 {line} 行：區塊註解沒有結尾")
            line += src.count("\n", s, p)
            pos = p
            continue
        if g == "rstr":
            hashes = m.group().count("#")
            closing = '"' + "#" * hashes
            q = src.find(closing, e)
            if q < 0:
                toks.errors.append(f"第 {line} 行：raw string 沒有結尾")
                end_pos = n
            else:
                end_pos = q + len(closing)
            kind.append(STR)
            text.append(src[s:end_pos])
            lines.append(line)
            line += src.count("\n", s, end_pos)
            ends.append(line)
            pos = end_pos
            continue
        t = m.group()
        if g == "str":
            kind.append(STR)
            text.append(t)
        elif g == "chr":
            kind.append(STR)
            text.append(t)
        elif g == "lt":
            kind.append(LT)
            text.append(t)
        elif g in ("id", "rid"):
            kind.append(ID)
            text.append(t)
        elif g == "num":
            kind.append(NUM)
            text.append(t)
        else:
            kind.append(PUNCT)
            text.append(t)
        lines.append(line)
        line += t.count("\n")
        ends.append(line)
        pos = e
    # 括號配對
    stack: list[int] = []
    for i, t in enumerate(text):
        if kind[i] != PUNCT:
            continue
        if t in _OPEN:
            stack.append(i)
        elif t in _CLOSE:
            if stack and _OPEN[text[stack[-1]]] == t:
                j = stack.pop()
                toks.match[j] = i
                toks.match[i] = j
            else:
                toks.errors.append(f"第 {lines[i]} 行：括號 {t!r} 沒有對應的開括號")
    for j in stack:
        toks.errors.append(f"第 {lines[j]} 行：括號 {text[j]!r} 沒有對應的閉括號")
    return toks


# ---------------------------------------------------------------------------------------
# cfg 述詞（三值邏輯：True／False／None＝未知）
# ---------------------------------------------------------------------------------------
Pred = tuple  # ("atom", name) | ("kv", key, value) | ("not"|"all"|"any", [Pred…])


def _parse_pred(toks: Tokens, i: int, hi: int) -> tuple[Pred, int]:
    """從 i 解析一個述詞，回傳（述詞, 下一個索引）；hi 為可用範圍上界（不含）。"""
    if i >= hi or toks.kind[i] != ID:
        raise ValueError("cfg 述詞格式不明")
    name = toks.text[i]
    j = i + 1
    if j < hi and toks.text[j] == "(" and toks.kind[j] == PUNCT:
        close = toks.match[j]
        items: list[Pred] = []
        k = j + 1
        while k < close:
            pred, k = _parse_pred(toks, k, close)
            items.append(pred)
            if k < close and toks.text[k] == ",":
                k += 1
        return (name, items), close + 1
    if j < hi and toks.text[j] == "=" and toks.kind[j] == PUNCT and j + 1 < hi and toks.kind[j + 1] == STR:
        return ("kv", name, toks.text[j + 1].strip('"')), j + 2
    return ("atom", name), j


def eval_pred(pred: Pred, *, test: bool | None = False, fakes: bool | None = False, platform: str | None = None) -> bool | None:
    """三值求值。預設：test＝假、test-fakes＝假；其餘（unix、windows、target_os、其他 feature…）未知。

    給了 `platform` 時，`unix`／`windows`／`target_os`／`target_family` 代入該平台的值。
    """
    head = pred[0]
    if head == "atom":
        if pred[1] == "test":
            return test
        if platform is not None and pred[1] in PLATFORM_FAMILY.values():
            return pred[1] == PLATFORM_FAMILY[platform]
        return None
    if head == "kv":
        if pred[1] == "feature" and pred[2] == TEST_FEATURE:
            return fakes
        if platform is not None and pred[1] == "target_os":
            return pred[2] == platform
        if platform is not None and pred[1] == "target_family":
            return pred[2] == PLATFORM_FAMILY[platform]
        return None
    items = [eval_pred(p, test=test, fakes=fakes, platform=platform) for p in pred[1]]
    if head == "not":
        v = items[0] if items else None
        return None if v is None else (not v)
    if head == "all":
        if any(v is False for v in items):
            return False
        return None if any(v is None for v in items) else True
    if head == "any":
        if any(v is True for v in items):
            return True
        return None if any(v is None for v in items) else False
    return None


def pred_text(pred: Pred) -> str:
    head = pred[0]
    if head == "atom":
        return pred[1]
    if head == "kv":
        return f'{pred[1]} = "{pred[2]}"'
    return f"{head}({', '.join(pred_text(p) for p in pred[1])})"


@dataclass
class Attr:
    start: int  # `#` 的索引
    end: int  # `]` 的索引
    name: str  # 路徑，例如 cfg、test、tokio::test、path
    cfg: Pred | None = None
    path_value: str | None = None
    inner: bool = False

    def definitely_test_only(self) -> str | None:
        """若此屬性確定使節點只在測試組態編譯，回傳理由字串，否則 None。"""
        if self.name == "cfg" and self.cfg is not None:
            if eval_pred(self.cfg, test=False, fakes=False) is False:
                return f"cfg({pred_text(self.cfg)})"
            return None
        if self.name in ("test", "bench") or self.name.endswith("::test"):
            return f"#[{self.name}]"
        return None

    def absent_on(self) -> frozenset[str]:
        """--all-features 量測下，此屬性確定使節點不在哪些平台編譯（無法判定的平台不列入）。"""
        if self.name != "cfg" or self.cfg is None:
            return frozenset()
        return frozenset(p for p in PLATFORM_FAMILY if eval_pred(self.cfg, test=False, fakes=True, platform=p) is False)

    def only_without_fakes(self) -> bool:
        """cfg 僅在 test-fakes 關閉時才成立（--all-features 不會編譯）。"""
        if self.name != "cfg" or self.cfg is None:
            return False
        off = eval_pred(self.cfg, test=False, fakes=False)
        on = eval_pred(self.cfg, test=False, fakes=True)
        return off is not False and on is False


def _parse_attr(toks: Tokens, i: int) -> tuple[Attr | None, int]:
    """i 指向 `#`。回傳（屬性或 None, 屬性之後的索引）。"""
    n = len(toks)
    j = i + 1
    inner = False
    if j < n and toks.text[j] == "!" and toks.kind[j] == PUNCT:
        inner = True
        j += 1
    if j >= n or toks.text[j] != "[" or toks.kind[j] != PUNCT or j not in toks.match:
        return None, i + 1
    close = toks.match[j]
    k = j + 1
    parts: list[str] = []
    while k < close and toks.kind[k] == ID:
        parts.append(toks.text[k])
        if k + 1 < close and toks.text[k + 1] == "::":
            k += 2
            continue
        k += 1
        break
    name = "::".join(parts)
    attr = Attr(start=i, end=close, name=name, inner=inner)
    if name == "cfg" and k < close and toks.text[k] == "(":
        try:
            pred, _ = _parse_pred(toks, k + 1, toks.match[k])
            attr.cfg = pred
        except (ValueError, KeyError):
            attr.cfg = None
    elif name == "path" and k + 1 < close and toks.text[k] == "=" and toks.kind[k + 1] == STR:
        attr.path_value = toks.text[k + 1].strip('"')
    return attr, close + 1


# ---------------------------------------------------------------------------------------
# 屬性所附掛的語法節點範圍
# ---------------------------------------------------------------------------------------
_BODY_KW = {"fn", "struct", "enum", "union", "trait", "impl", "mod", "macro_rules"}
_SEMI_KW = {"use", "static", "type", "crate", "let"}
_MODIFIERS = {"default", "unsafe", "async", "const", "extern", "safe"}
_CONT_AFTER_BRACE = {".", "?", ";", ",", "+", "-", "*", "/", "%", "&", "|", "^", "==", "!=", "<", ">", "<=", ">=", "&&", "||"}
# 區塊型運算式在陳述式／match 分支位置時，`}` 之後不接二元運算子（`*`、`-`、`&`、`|` 是下一段程式碼的開頭）
_BLOCK_HEADS = {"if", "match", "loop", "while", "for", "unsafe"}
_AFTER_BLOCK_STMT = {".", "?", ";", ","}
# 泛型的閉合 `>` 之後只會出現這些（巢狀時另可接 `>`）；其他（運算元）表示 `<`／`>` 其實是比較運算子
_AFTER_GENERIC = {",", ")", "]", "}", ";", "=", "+", "|", ":"}
_AFTER_GENERIC_WORDS = {"for", "where", "as"}


class ScanError(Exception):
    pass


def _node_extent(toks: Tokens, j: int) -> int:
    """j 為被附掛節點的第一個索引；回傳節點最後一個索引（含）。無法判定時丟 ScanError。"""
    n = len(toks)
    kind, text, match = toks.kind, toks.text, toks.match
    if j >= n or (kind[j] == PUNCT and text[j] in _CLOSE):
        raise ScanError("屬性後沒有可判定的語法節點")
    k = j
    if text[k] == "pub" and kind[k] == ID:
        k += 1
        if k < n and text[k] == "(" and k in match:
            k = match[k] + 1
    while k < n and kind[k] == ID and text[k] in _MODIFIERS:
        if text[k] == "const" and not (k + 1 < n and text[k + 1] in ("fn", "unsafe", "async", "extern")):
            break
        k += 1
        if text[k - 1] == "extern" and k < n and kind[k] == STR:
            k += 1
    if k >= n:
        raise ScanError("屬性後沒有可判定的語法節點")
    kw = text[k]
    if kind[k] == PUNCT and kw == "{":
        end = match[k]
        if end + 1 < n and kind[end + 1] == PUNCT and text[end + 1] == ";":
            end += 1  # 區塊陳述式緊接的 `;` 屬同一陳述式
        return end
    if kind[k] == ID and kw in _BODY_KW:
        return _scan_body(toks, k)
    if kind[k] == ID and kw in _SEMI_KW or (kind[k] == ID and kw == "const"):
        return _scan_semi(toks, k)
    return _scan_generic(toks, j)


def _scan_body(toks: Tokens, k: int) -> int:
    n = len(toks)
    p = k
    while p < n:
        t, kd = toks.text[p], toks.kind[p]
        if kd == PUNCT:
            if t == ";":
                return p
            if t == "{":
                return toks.match[p]
            if t in _OPEN:
                p = toks.match[p] + 1
                continue
            if t in _CLOSE:
                raise ScanError("項目在結尾前遇到外層的閉括號")
        p += 1
    raise ScanError("項目沒有結尾")


def _scan_semi(toks: Tokens, k: int) -> int:
    n = len(toks)
    p = k
    while p < n:
        t, kd = toks.text[p], toks.kind[p]
        if kd == PUNCT:
            if t == ";":
                return p
            if t in _OPEN:
                p = toks.match[p] + 1
                continue
            if t in _CLOSE:
                raise ScanError("陳述式在 `;` 前遇到外層的閉括號")
        p += 1
    raise ScanError("陳述式沒有結尾")


def _stmt_position(toks: Tokens, j: int) -> bool:
    """節點（起於 j）跳過前面的屬性後緊接 `{`、`}`、`;` 或檔頭：位於陳述式位置。"""
    k = j - 1
    while k >= 0 and toks.kind[k] == PUNCT and toks.text[k] == "]" and k in toks.match:
        o = toks.match[k] - 1
        if o >= 0 and toks.text[o] == "!":
            o -= 1
        if o < 0 or toks.text[o] != "#":
            break
        k = o - 1
    return k < 0 or (toks.kind[k] == PUNCT and toks.text[k] in ("{", "}", ";"))


def _block_like_start(toks: Tokens, s: int) -> bool:
    """s 起的運算式是否為區塊型：`if`／`match`／迴圈（含標籤）、`unsafe` 與裸區塊、大括號巨集呼叫。"""
    n, kind, text = len(toks), toks.kind, toks.text
    if s + 1 < n and kind[s] == LT and text[s + 1] == ":":
        s += 2
    if s >= n:
        return False
    if (kind[s] == ID and text[s] in _BLOCK_HEADS) or (kind[s] == PUNCT and text[s] == "{"):
        return True
    while s + 2 < n and kind[s] == ID and text[s + 1] == "::":
        s += 2
    return s + 2 < n and kind[s] == ID and text[s + 1] == "!" and kind[s + 2] == PUNCT and text[s + 2] == "{"


def _closes_generic(toks: Tokens, p: int, nested: bool) -> bool:
    """p 指向 `<`：找得到配對的 `>` 且其後的 token 只會跟在型別後面時才當泛型；否則當比較（少扣不多扣）。

    `nested`＝p 已在另一個泛型內；只有這時配對的 `>` 後面可以再接 `>`（否則 `>>` 是位移運算）。
    """
    n, kind, text, match = len(toks), toks.kind, toks.text, toks.match
    depth, q = 0, p
    while q < n:
        if kind[q] == PUNCT:
            t = text[q]
            if t in _OPEN and q in match:
                q = match[q] + 1
                continue
            if t == "<":
                depth += 1
            elif t == ">":
                depth -= 1
                if depth == 0:
                    break
            elif t in _CLOSE or t in (";", "=>"):
                return False
        q += 1
    if q >= n:
        return False
    nxt = q + 1
    if nxt >= n:
        return True
    if kind[nxt] == PUNCT:
        return text[nxt] in _AFTER_GENERIC or (nested and text[nxt] == ">")
    return kind[nxt] == ID and text[nxt] in _AFTER_GENERIC_WORDS


def _scan_generic(toks: Tokens, j: int) -> int:
    """陳述式、match 分支、欄位、引數：在深度 0 遇到 `;`、`,`、`=>` 的區塊、或外層閉括號時結束。"""
    n = len(toks)
    kind, text, match = toks.kind, toks.text, toks.match
    p = j
    angle = 0
    last = j
    block_at = j if _stmt_position(toks, j) and _block_like_start(toks, j) else -1  # 區塊型運算式起點
    while p < n:
        t, kd = text[p], kind[p]
        if kd == PUNCT:
            if t == ";":
                return p
            if t == "," and angle == 0:
                return p
            if t in _CLOSE:
                if p == j:
                    raise ScanError("屬性後沒有可判定的語法節點")
                return last
            if t == "=>" and angle == 0:
                q = p + 1
                if q < n and text[q] == "{" and kind[q] == PUNCT:
                    end = match[q]
                    if end + 1 < n and text[end + 1] == ",":
                        end += 1
                    return end
                block_at = q if _block_like_start(toks, q) else -1  # match 分支本體比照陳述式
                p += 1
                continue
            if t == "<" and p > j and (
                text[p - 1] == "::" or (kind[p - 1] == ID and text[p - 1][:1].isupper() and _closes_generic(toks, p, angle > 0))
            ):
                angle += 1
            elif t == ">" and angle > 0:
                angle -= 1
            elif t in _OPEN:
                end = match[p]
                last = end
                if t == "{":
                    nxt = end + 1
                    if nxt >= n:
                        return end
                    nt, nk = text[nxt], kind[nxt]
                    if nk == PUNCT and nt in _CLOSE:
                        return end
                    # 條件式裡的 `unsafe { … }`（不是起點本身）是運算元，不是本體
                    operand = p - 1 > block_at and kind[p - 1] == ID and text[p - 1] == "unsafe"
                    if block_at >= 0 and not operand:
                        cont = (nk == ID and nt == "else") or (nk == PUNCT and nt in _AFTER_BLOCK_STMT)
                    else:
                        cont = (nk == ID and nt in ("else", "as")) or (nk == PUNCT and nt in _CONT_AFTER_BRACE)
                    if not cont:
                        return end
                p = end + 1
                continue
        last = p
        p += 1
    raise ScanError("陳述式沒有結尾")


# ---------------------------------------------------------------------------------------
# 單檔掃描
# ---------------------------------------------------------------------------------------
@dataclass
class Region:
    start: int  # 起始行（含屬性行）
    end: int
    reason: str


@dataclass
class NotFakesRegion:
    file: str
    start: int
    end: int


@dataclass
class FnRange:
    start: int
    end: int
    name: str
    body: bool
    absent: frozenset[str] = frozenset()  # 確定不編譯此函式的平台


@dataclass
class ModDecl:
    name: str
    chain: tuple[str, ...]
    path_attr: str | None
    line: int
    excluded: str | None  # 宣告本身被扣除的理由（屬性或位於被扣除區段內）
    absent: frozenset[str] = frozenset()  # 確定不編譯此宣告的平台


@dataclass
class FileScan:
    rel: str
    n_lines: int
    sha256: str
    lines: list[str]
    regions: list[Region] = field(default_factory=list)
    whole_reason: str | None = None  # 檔頭 `#![cfg(...)]` 使整檔為測試碼
    fns: list[FnRange] = field(default_factory=list)
    decls: list[ModDecl] = field(default_factory=list)
    not_fakes: list[tuple[int, int]] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    shared_lines: set[int] = field(default_factory=set)  # 有扣除區段以外 token 的行
    absent: frozenset[str] = frozenset()  # 檔頭屬性確定使整檔不編譯的平台
    absent_lines: dict[str, set[int]] = field(default_factory=dict)  # 平台 → 該平台確定不編譯其記號的行號
    _excl_by_line: dict[int, str] | None = None
    _fn_by_line: list[str] | None = None

    def line_exclusion(self, line: int) -> str | None:
        if self._excl_by_line is None:
            d: dict[int, str] = {}
            for r in self.regions:
                for ln in range(r.start, r.end + 1):
                    if ln not in self.shared_lines:
                        d.setdefault(ln, r.reason)
            self._excl_by_line = d
        return self._excl_by_line.get(line)

    def function_at(self, line: int) -> str:
        if self._fn_by_line is None:
            arr = ["-"] * (self.n_lines + 2)
            for f in sorted(self.fns, key=lambda f: (f.start, -f.end)):
                for ln in range(f.start, min(f.end, self.n_lines) + 1):
                    arr[ln] = f.name
            self._fn_by_line = arr
        if 1 <= line < len(self._fn_by_line):
            return self._fn_by_line[line]
        return "-"




_NOT_TYPE_WORDS = {"dyn", "mut", "const", "unsafe", "impl"}
_ITEM_PREV = {";", "{", "}", "]", ")"}


def _impl_self_name(toks: Tokens, p: int, body_open: int) -> str:
    """impl 標頭（p 指向 `impl`，body_open 為 `{`）的 Self 型別名稱（路徑最後一段）。"""
    text, kind, match = toks.text, toks.kind, toks.match
    k = p + 1
    if k < body_open and text[k] == "<" and kind[k] == PUNCT:
        depth = 0
        while k < body_open:
            if kind[k] == PUNCT and text[k] == "<":
                depth += 1
            elif kind[k] == PUNCT and text[k] == ">":
                depth -= 1
                if depth == 0:
                    k += 1
                    break
            k += 1
    q, for_idx = k, -1
    while q < body_open:
        if kind[q] == PUNCT and text[q] in _OPEN:
            q = match[q] + 1
            continue
        if kind[q] == ID and text[q] == "where":
            break
        if kind[q] == ID and text[q] == "for":
            for_idx = q
            break
        q += 1
    q = for_idx + 1 if for_idx >= 0 else k
    name = "_"
    while q < body_open:
        if kind[q] == ID:
            if text[q] == "where":
                break
            if text[q] in _NOT_TYPE_WORDS:
                q += 1
                continue
            name = text[q]
            if q + 1 < body_open and text[q + 1] == "::":
                q += 2
                continue
            break
        if kind[q] == PUNCT and text[q] in _OPEN:
            break
        q += 1
    return name


def _header_end(toks: Tokens) -> tuple[list[Attr], int]:
    """檔頭連續的內層屬性（`#![...]`）與其後第一個索引。"""
    attrs: list[Attr] = []
    p, n = 0, len(toks)
    while p < n and toks.kind[p] == PUNCT and toks.text[p] == "#":
        a, nxt = _parse_attr(toks, p)
        if a is None or not a.inner:
            break
        attrs.append(a)
        p = nxt
    return attrs, p


def scan_text(rel: str, src: str, raw: bytes | None = None) -> FileScan:
    toks = tokenize(src)
    lines = src.split("\n")
    fs = FileScan(
        rel=rel,
        n_lines=len(lines) - (1 if lines and lines[-1] == "" else 0),
        sha256=hashlib.sha256(raw if raw is not None else src.encode("utf-8")).hexdigest(),
        lines=lines,
    )
    fs.errors.extend(f"{rel}: {e}" for e in toks.errors)
    n = len(toks)
    kind, text, tline, tend, match = toks.kind, toks.text, toks.line, toks.end, toks.match
    header, p = _header_end(toks)
    for a in header:
        why = a.definitely_test_only()
        if why:
            fs.whole_reason = f"檔頭 #![{why}]"
        fs.absent |= a.absent_on()
    mod_stack: list[tuple[str, int]] = []  # (名稱, 閉括號索引)
    ctx_stack: list[tuple[int, str, str]] = []  # (閉括號索引, 種類, 名稱)
    path_for: dict[int, str] = {}  # `mod` 關鍵字索引 → #[path] 值
    excluded_ranges: list[tuple[int, int]] = []  # 扣除區段的 token 起訖索引
    absent_ranges: list[tuple[int, int, frozenset[str]]] = []  # 平台限定區段的 token 起訖索引與不編譯的平台
    gates: list[tuple[int, frozenset[str]]] = []  # (節點最後索引, 確定不編譯的平台)

    def gated() -> frozenset[str]:
        return frozenset().union(*(g for _, g in gates))

    while p < n:
        while gates and p > gates[-1][0]:
            gates.pop()
        while mod_stack and p > mod_stack[-1][1]:
            mod_stack.pop()
        while ctx_stack and p > ctx_stack[-1][0]:
            ctx_stack.pop()
        k, t = kind[p], text[p]
        if k == PUNCT and t == "#":
            attr, nxt = _parse_attr(toks, p)
            if attr is None:
                p += 1
                continue
            if attr.inner:
                p = nxt
                continue
            attrs = [attr]
            q = nxt
            while q < n and kind[q] == PUNCT and text[q] == "#":
                a2, n2 = _parse_attr(toks, q)
                if a2 is None or a2.inner:
                    break
                attrs.append(a2)
                q = n2
            reasons = [r for r in (a.definitely_test_only() for a in attrs) if r]
            path_attr = next((a.path_value for a in attrs if a.path_value), None)
            try:
                end_idx = _node_extent(toks, q)
            except ScanError as exc:
                fs.errors.append(f"{rel}:{tline[p]}: {exc}（屬性 {attr.name}）")
                p = q
                continue
            if reasons:
                fs.regions.append(Region(tline[p], tend[end_idx], f"{reasons[0]} 於 {rel}:{tline[p]}"))
                excluded_ranges.append((p, end_idx))
                _collect_decls_in(toks, q, end_idx, fs, [m for m, _ in mod_stack], reasons[0])
                p = end_idx + 1
                continue
            if any(a.only_without_fakes() for a in attrs):
                fs.not_fakes.append((tline[p], tend[end_idx]))
            absent = frozenset().union(*(a.absent_on() for a in attrs))
            if absent:
                gates.append((end_idx, absent))
                absent_ranges.append((p, end_idx, absent))
            if path_attr is not None:
                mk = q
                if mk < n and text[mk] == "pub":
                    mk += 1
                    if mk < n and text[mk] == "(" and mk in match:
                        mk = match[mk] + 1
                path_for[mk] = path_attr
            p = q
            continue
        if k == ID:
            if t == "mod" and p + 1 < n and kind[p + 1] == ID:
                name = text[p + 1]
                if p + 2 < n and kind[p + 2] == PUNCT and text[p + 2] == ";":
                    fs.decls.append(ModDecl(name, tuple(m for m, _ in mod_stack), path_for.pop(p, None), tline[p], None, gated()))
                elif p + 2 < n and kind[p + 2] == PUNCT and text[p + 2] == "{" and (p + 2) in match:
                    path_for.pop(p, None)
                    mod_stack.append((name, match[p + 2]))
            elif t == "impl" and (p == 0 or text[p - 1] in _ITEM_PREV or text[p - 1] in ("unsafe", "default", "pub")):
                q = p + 1
                while q < n and not (kind[q] == PUNCT and text[q] in ("{", ";")):
                    if kind[q] == PUNCT and text[q] in ("(", "["):
                        q = match.get(q, q) + 1
                        continue
                    q += 1
                if q < n and text[q] == "{" and q in match:
                    ctx_stack.append((match[q], "impl", _impl_self_name(toks, p, q)))
            elif t == "trait" and p + 1 < n and kind[p + 1] == ID:
                q = p + 2
                while q < n and not (kind[q] == PUNCT and text[q] in ("{", ";")):
                    if kind[q] == PUNCT and text[q] in ("(", "["):
                        q = match.get(q, q) + 1
                        continue
                    q += 1
                if q < n and text[q] == "{" and q in match:
                    ctx_stack.append((match[q], "trait", text[p + 1]))
            elif t == "fn" and p + 1 < n and kind[p + 1] == ID and not (p > 0 and text[p - 1] == "."):
                name = text[p + 1]
                q, body_open = p + 2, -1
                while q < n:
                    if kind[q] == PUNCT:
                        if text[q] == ";":
                            break
                        if text[q] == "{":
                            body_open = q
                            break
                        if text[q] in ("(", "["):
                            q = match.get(q, q) + 1
                            continue
                    q += 1
                qual = f"{ctx_stack[-1][2]}::{name}" if ctx_stack else name
                if body_open >= 0 and body_open in match:
                    fs.fns.append(FnRange(tline[p], tend[match[body_open]], qual, True, gated()))
                    ctx_stack.append((match[body_open], "fn", qual))
                else:
                    fs.fns.append(FnRange(tline[p], tend[min(q, n - 1)], qual, False))
        p += 1
    fs.regions.sort(key=lambda r: (r.start, r.end))
    if excluded_ranges:
        inside = bytearray(n)
        for a, b in excluded_ranges:
            inside[a : b + 1] = b"\x01" * (b - a + 1)
        fs.shared_lines = {ln for i in range(n) if not inside[i] for ln in range(tline[i], tend[i] + 1)}
    for plat in PLATFORM_FAMILY:
        if plat in fs.absent:
            fs.absent_lines[plat] = set(range(1, fs.n_lines + 1))
        elif absent_ranges:
            al: set[int] = set()
            for a, b, ab in absent_ranges:
                if plat in ab:
                    for i in range(a, b + 1):
                        al.update(range(tline[i], tend[i] + 1))
            if al:
                fs.absent_lines[plat] = al
    return fs


def _collect_decls_in(toks: Tokens, lo: int, hi: int, fs: FileScan, chain: list[str], reason: str) -> None:
    """被扣除區段內的 `mod x;`：登記為被扣除的宣告（其檔案不得因而被視為產品碼）。"""
    stack: list[tuple[str, int]] = []
    n = len(toks)
    p = lo
    while p <= hi and p < n:
        while stack and p > stack[-1][1]:
            stack.pop()
        if toks.kind[p] == ID and toks.text[p] == "mod" and p + 1 < n and toks.kind[p + 1] == ID:
            name = toks.text[p + 1]
            if p + 2 < n and toks.text[p + 2] == ";":
                fs.decls.append(ModDecl(name, tuple(chain + [m for m, _ in stack]), None, toks.line[p], reason))
            elif p + 2 < n and toks.text[p + 2] == "{" and (p + 2) in toks.match:
                stack.append((name, toks.match[p + 2]))
        p += 1


# ---------------------------------------------------------------------------------------
# 樹掃描
# ---------------------------------------------------------------------------------------
@dataclass
class NotFakesSite:
    file: str
    start: int
    end: int


@dataclass
class Root:
    path: str  # 相對 root 的 posix 路徑
    test_only: str | None  # 扣除理由（required-features 含 test-fakes）


class TreeScan:
    def __init__(self) -> None:
        self.files: dict[str, FileScan] = {}
        self.whole: dict[str, str] = {}  # 整檔扣除：rel → 理由
        self.errors: list[str] = []
        self.not_test_fakes: list[NotFakesSite] = []
        self.orphans: list[str] = []
        self.compiled: dict[str, set[str]] = {}  # 平台 → 該平台模組樹內、未被確定排除的產品檔

    def file_excluded(self, rel: str) -> bool:
        return rel in self.whole

    def exclusion(self, rel: str, line: int) -> str | None:
        if rel in self.whole:
            return self.whole[rel]
        fs = self.files.get(rel)
        if fs is None:
            return None
        return fs.line_exclusion(line)

    def function_at(self, rel: str, line: int) -> str:
        fs = self.files.get(rel)
        return fs.function_at(line) if fs else "-"

    def line_text(self, rel: str, line: int) -> str:
        fs = self.files[rel]
        return fs.lines[line - 1] if 1 <= line <= len(fs.lines) else ""

    def sha256(self, rel: str) -> str:
        return self.files[rel].sha256

    def n_lines(self, rel: str) -> int:
        return self.files[rel].n_lines

    def product_function_files(self) -> list[str]:
        """未被整檔扣除、且含有「非測試碼」函式本體的檔案。"""
        out = []
        for rel, fs in self.files.items():
            if rel in self.whole:
                continue
            if any(f.body for f in fs.fns):
                out.append(rel)
        return sorted(out)

    def expected_function_files(self, platform: str) -> list[str]:
        """該平台會編譯、且含有產品碼函式本體的檔案：量測完整時必定出現在該平台的 lcov。"""
        return sorted(
            rel
            for rel in self.compiled.get(platform, ())
            if rel not in self.whole and any(f.body and platform not in f.absent for f in self.files[rel].fns)
        )

    def product_functions(self, rel: str) -> list[FnRange]:
        fs = self.files.get(rel)
        if fs is None or rel in self.whole:
            return []
        return [f for f in fs.fns if f.body]

    def line_compiled_on(self, rel: str, line: int, platform: str) -> bool:
        """回傳 `platform` 是否可能編譯 `(rel, line)`（保守：無法證明確定不編譯時回 True）。"""
        if rel in self.whole or rel not in self.compiled.get(platform, ()):
            return False
        fs = self.files.get(rel)
        if fs is None or fs.line_exclusion(line) is not None:
            return False
        return line not in fs.absent_lines.get(platform, ())

    def function_range_at(self, rel: str, line: int) -> FnRange | None:
        """包含 `line` 的最內層產品碼函式本體範圍；不在函式本體內時回傳 None。"""
        fs = self.files.get(rel)
        if fs is None or rel in self.whole:
            return None
        cands = [f for f in fs.fns if f.body and f.start <= line <= f.end]
        if not cands:
            return None
        return min(cands, key=lambda f: (f.end - f.start, -f.start))

    def not_fakes_contains(self, rel: str, line: int) -> bool:
        fs = self.files.get(rel)
        return fs is not None and any(a <= line <= b for a, b in fs.not_fakes)


def _discover_roots(root: Path, crate: str) -> list[Root]:
    cdir = root / "crates" / crate
    src = cdir / "src"
    roots: dict[str, Root] = {}

    def add(path: Path, test_only: str | None) -> None:
        try:
            rel = path.relative_to(root).as_posix()
        except ValueError:
            return
        if (root / rel).is_file() and rel not in roots:
            roots[rel] = Root(rel, test_only)

    manifest: dict = {}
    mf = cdir / "Cargo.toml"
    if mf.is_file():
        try:
            manifest = tomllib.loads(mf.read_text(encoding="utf-8"))
        except tomllib.TOMLDecodeError:
            manifest = {}
    lib = manifest.get("lib", {}) if isinstance(manifest.get("lib"), dict) else {}
    add(cdir / lib.get("path", "src/lib.rs"), None)
    pkg_name = manifest.get("package", {}).get("name") if isinstance(manifest.get("package"), dict) else None
    for b in manifest.get("bin", []) or []:
        if not isinstance(b, dict):
            continue
        name = b.get("name")
        path = b.get("path") or (f"src/bin/{name}.rs" if name != pkg_name else "src/main.rs")
        feats = b.get("required-features") or []
        why = f"[[bin]] {name} 需要特性 {TEST_FEATURE}" if TEST_FEATURE in feats else None
        add(cdir / path, why)
    add(src / "main.rs", None)
    if (src / "bin").is_dir():
        for f in sorted((src / "bin").glob("*.rs")):
            add(f, None)
        for f in sorted((src / "bin").glob("*/main.rs")):
            add(f, None)
    return list(roots.values())


def _resolve_decl(root: Path, file_rel: str, is_rootlike: bool, d: ModDecl) -> list[str]:
    fpath = (root / file_rel)
    cands: list[Path] = []
    if d.path_attr:
        base = fpath.parent.joinpath(*d.chain) if d.chain else fpath.parent
        cands.append(base / d.path_attr)
    else:
        base = fpath.parent if is_rootlike else fpath.parent / fpath.stem
        base = base.joinpath(*d.chain) if d.chain else base
        cands += [base / f"{d.name}.rs", base / d.name / "mod.rs"]
    out = []
    for c in cands:
        try:
            out.append(c.resolve().relative_to(root.resolve()).as_posix())
        except ValueError:
            continue
    return out


def scan_tree(root: Path, crates: tuple[str, ...] = DEFAULT_CRATES) -> TreeScan:
    root = Path(root)
    scan = TreeScan()
    # 1) 讀取並掃描每個 crates/<c>/src/**/*.rs
    for crate in crates:
        src = root / "crates" / crate / "src"
        if not src.is_dir():
            continue
        for path in sorted(src.rglob("*.rs")):
            rel = path.relative_to(root).as_posix()
            raw = path.read_bytes()
            fs = scan_text(rel, raw.decode("utf-8", errors="replace"), raw)
            scan.files[rel] = fs
            scan.errors.extend(fs.errors)
    # 2) 模組樹：從產品根沿未被扣除的 `mod x;` 走；其餘整檔扣除
    reachable: set[str] = set()
    root_reason: dict[str, str] = {}
    for crate in crates:
        for r in _discover_roots(root, crate):
            if r.path in scan.files:
                if r.test_only:
                    root_reason[r.path] = r.test_only
                else:
                    reachable.add(r.path)
    product_roots = sorted(reachable)
    work = list(reachable)
    declared_excluded: dict[str, str] = {}
    all_root_paths = set(reachable) | set(root_reason)
    # 被扣除宣告所引入的檔案（用於說明理由）
    for rel, fs in scan.files.items():
        for d in fs.decls:
            if d.excluded:
                for c in _resolve_decl(root, rel, rel in all_root_paths or Path(rel).name in ("mod.rs", "lib.rs", "main.rs"), d):
                    if c in scan.files:
                        declared_excluded.setdefault(c, f"{d.excluded} 的 `mod {d.name};`（{rel}:{d.line}）")
    while work:
        rel = work.pop()
        fs = scan.files[rel]
        if fs.whole_reason:
            continue
        rootlike_file = rel in all_root_paths or Path(rel).name in ("mod.rs", "lib.rs", "main.rs")
        for d in fs.decls:
            if d.excluded:
                continue
            cands = _resolve_decl(root, rel, rootlike_file, d)
            found = [c for c in cands if c in scan.files]
            if not found:
                scan.errors.append(f"{rel}:{d.line}: `mod {d.name};` 找不到對應檔案（{', '.join(cands)}）")
                continue
            for c in found:
                if c not in reachable:
                    reachable.add(c)
                    work.append(c)
    # 被扣除的檔案再往下引入的子模組：沿宣告傳遞理由，不算孤兒
    why_excluded: dict[str, str] = dict(root_reason)
    why_excluded.update(declared_excluded)
    queue = [r for r in why_excluded if r not in reachable]
    while queue:
        rel = queue.pop()
        rootlike_file = rel in all_root_paths or Path(rel).name in ("mod.rs", "lib.rs", "main.rs")
        for d in scan.files[rel].decls:
            for c in _resolve_decl(root, rel, rootlike_file, d):
                if c in scan.files and c not in why_excluded and c not in reachable:
                    why_excluded[c] = why_excluded[rel]
                    queue.append(c)
    # 逐平台的模組樹：確定不編譯的宣告（`#[cfg(windows)] mod x;` 之類）不往下走
    for platform in PLATFORM_FAMILY:
        seen: set[str] = set()
        queue = list(product_roots)
        while queue:
            rel = queue.pop()
            fs = scan.files[rel]
            if rel in seen or fs.whole_reason or platform in fs.absent:
                continue
            seen.add(rel)
            rootlike_file = rel in all_root_paths or Path(rel).name in ("mod.rs", "lib.rs", "main.rs")
            for d in fs.decls:
                if d.excluded or platform in d.absent:
                    continue
                queue.extend(c for c in _resolve_decl(root, rel, rootlike_file, d) if c in scan.files)
        scan.compiled[platform] = seen
    for rel, fs in scan.files.items():
        if fs.whole_reason:
            scan.whole[rel] = fs.whole_reason
        elif rel not in reachable:
            if rel in why_excluded:
                scan.whole[rel] = why_excluded[rel]
            else:
                scan.whole[rel] = "不在任何模組樹內（沒有被產品根或測試宣告引用）"
                scan.orphans.append(rel)
    # 子模組沿被整檔扣除的父檔一併扣除：未被產品根到達的檔案已全部扣除；其宣告引入的子檔也不在 reachable 內
    for rel, fs in scan.files.items():
        if rel in scan.whole:
            continue
        for a, b in fs.not_fakes:
            scan.not_test_fakes.append(NotFakesSite(rel, a, b))
    return scan
