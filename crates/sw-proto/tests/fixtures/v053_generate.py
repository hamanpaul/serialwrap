"""以 Python 3.12／PyYAML 6.0.3 產生補測資料；不讀取使用者設定。

重建：LC_ALL=C python3.12 crates/sw-proto/tests/fixtures/v053_generate.py
輸入與期望同存 v053_oracles.json；未修改既有契約 golden。
"""

import datetime
import json
import locale
from pathlib import Path
import re
import shlex
import sys
import urllib.parse

import yaml

assert sys.version_info[:2] == (3, 12)
assert yaml.__version__ == "6.0.3"
locale.setlocale(locale.LC_TIME, "C")
rows = []


def add(op, text, expected, **extra):
    rows.append(dict(op=op, input=text, expected=expected, **extra))


def tag(value):
    if value is None:
        return dict(t="null")
    if isinstance(value, bool):
        return dict(t="bool", v=value)
    if isinstance(value, int):
        return dict(t="int", v=str(value))
    if isinstance(value, float):
        return dict(t="float", v=repr(value))
    if isinstance(value, str):
        return dict(t="str", v=value)
    if isinstance(value, bytes):
        return dict(t="bin", v=value.hex())
    if isinstance(value, (datetime.date, datetime.datetime)):
        return dict(t="ts", v=str(value))
    if isinstance(value, dict):
        return dict(t="map", v=[[tag(k), tag(v)] for k, v in value.items()])
    if isinstance(value, (list, tuple)):
        return dict(t="seq", v=[tag(v) for v in value])
    if isinstance(value, set):
        # 僅使用同型且可排序的元素；不以 hash 隨機序作為期望。
        return dict(t="set", v=[tag(v) for v in sorted(value)])
    raise TypeError(type(value))


loads = [
    "!!int ''", "!!int '+'", "!!int '12z'", "!!int '0xZ'", "!!int '0b2'",
    "!!int '0o8'", "!!int '1::2'", "!!int '1:no'", "!!float '1:x'",
    "!!float 'bad'", "!!bool maybe", "!!timestamp bad", "!!timestamp 0000-01-01",
    "!!timestamp 2000-13-01", "!!timestamp 2001-02-29", "!!timestamp 2000-02-00",
    "!!timestamp 2000-01-01T24:00:00", "!!timestamp 2000-01-01T01:60:00",
    "!!timestamp 2000-01-01T01:00:60", "!!timestamp 2000-01-01T00:00:00+24:00",
    "!!timestamp 2000-01-01T00:00:00-23:99", "!!timestamp 2000-01-01T00:00:00+01:75",
    "!!timestamp 2000-01-01T00:00:00-00:00", "!!timestamp 2000-01-01T00:00:00-3",
    "!!timestamp 2000-01-01T00:00:00.123456789Z", "!!timestamp 2000-01-01T00:00:00.1",
    "!!int '-0x100000000000000000000000000000000000000'",
    "!!int '-1:" + "59:" * 30 + "59'",
    "!!binary 'A'", "!!binary 'AA'", "!!binary 'AAA'", "!!binary 'AA=A'",
    "!!binary 'aé'", "!!binary '/+8='", "!!binary '!Y Q==junk'",
    "!!str [a]", "!!str {a: b}", "!!set {? [a]: null}", "!!omap [a]",
    "!!pairs [{a: 1, b: 2}]", "!!map [a]", "!!seq {a: b}",
    "{<<: 2}", "{<<: [1]}", "{<<: !!set {a: null}}",
    "{<<: [!!set {a: null}]}", "{<<: [{a: 1}, {a: 2, b: 3}], c: 4}",
    "{<<: {a: 1}, a: 2}", "{=: x}", "=", "<<", "!unknown x",
    "a: &x foo\nb: *x\n", "a: *absent", "---\na\n---\nb\n",
    "a: |+ # keep\n  x\n\n", "a: >+\n  x\n\n",
    "a: |2+\n  x\n\n", "a: |+2\n  x\n\n", "\ufeffa: x\r\n",
    "a: [\n b,\n c\n]\n", "a: {\n b: c\n}\n", "a: [\n -\n]\n",
    "'\\'", '"x\\u0041"', "a: x\x01", "a: x\u007f", "a: x\ufffe",
    '"a\x85b"', '"a\\Nb"', "a: first\x85b: second\n",
    "{<<: !!str {a: b}}", "{<<: [!!str {a: b}]}",
    # CR 與 NEL 各自是換行，只有原始 CRLF 合併為一次。
    "x: |\n  a\r\x85  b\n", "x: |\n  a\r\n  b\n",
    "x: |\n  a\x85\r  b\n", "x: |\n  a\r\r\x85  b\n",
]
for text in loads:
    try:
        expected = tag(yaml.safe_load(text))
    except Exception:
        expected = dict(t="error")
    add("yaml_load", text, expected)

dump_inputs = [
    "{'': {a: 1, b: 2}}", "{'': [1, 2]}", '{"line\\nkey": [a, {b: c}]}',
    "{'" + "k" * 130 + "': {a: 1, b: [2, 3]}}",
    "!!set {}", "!!set {'': null, a: null}", "!!set {3: null, 1: null, 2: null}",
    "!!set {true: null, false: null}", "!!set {1.5: null, -2.5: null}",
    "!!set {2000-01-01: null, 1999-01-01: null}",
    "!!set {!!binary 'Yg==': null, !!binary 'YQ==': null}",
    "a: !!set {b: null, a: null}\nb: !!binary AAEC\nc: !!binary ''\nd: !!set {}",
    "- !!set {b: null, a: null}\n- !!set {}\n- !!binary AAEC\n- !!binary ''",
    "- [!!set {b: null, a: null}, !!binary AAEC, !!binary '', !!set {}]",
    "- {a: !!set {b: null}, b: !!binary AAEC}",
    "{true: a, false: b}", "{!!binary 'Yg==': a, !!binary 'YQ==': b}",
    "{2001-01-01: a, 2000-01-01: b}", "{a: 1, 2: b}",
    "{1: a, 1.5: b, -2: c, -1.5: d, .inf: e, -.inf: f}",
    "{340282366920938463463374607431768211456: a, 1.0e+40: b, -1: c}",
    "[null, true, false, 1.0, -0.0, .nan, .inf, -.inf, 1.0e+20, 1.0e-10]",
    "[[], {}, [a, [b, c]], {a: [b, c]}, {'': [a, b]}]",
    "!!binary " + "YWFh" * 40,
    "{!!binary '': a}", "!!set {!!binary '': null}",
    "- {!!binary YQ==: {a: 1, b: 2}}",
    "{!!binary YQ==: [1, 2]}",
]
for value in ["", "x\n", "\0\a\b\t\v\f\r\x1b\x85\xa0\u2028\u2029", "中😀", "'\"\\", " ", "x " * 90]:
    dump_inputs.append(json.dumps(value, ensure_ascii=False))
for text in dump_inputs:
    value = yaml.safe_load(text)
    for unicode in [False, True]:
        for sort in [False, True]:
            # 多元素 set 的未排序輸出受 Python hash seed 影響，不建立此種 fixture。
            def contains_set(v):
                return isinstance(v, set) or (isinstance(v, dict) and any(contains_set(x) for x in v.values())) or (isinstance(v, list) and any(contains_set(x) for x in v))
            if not sort and contains_set(value):
                continue
            add("yaml_dump", text, yaml.safe_dump(value, allow_unicode=unicode, sort_keys=sort, default_flow_style=False), unicode=unicode, sort=sort)

for text in ["a'bc'\"de\";x", "a\\ b&&c", "'a;b'|\"x\\qy\"", '"x\\\ny"', '"x\\\\y\\\"z"', "'';()<>|&", "x;\\|y", "'unterminated", '"unterminated', "x\\"]:
    lexer = shlex.shlex(text, posix=True, punctuation_chars=True)
    lexer.commenters = ""
    try:
        add("shlex", text, list(lexer))
    except ValueError as error:
        add("shlex_error", text, str(error))

fmt = "literal %% %a %A %b %h %B %c %C %d %D %e %F %g %G %H %I %j %k %l %m %M %n %p %r %R %S %t %T %X %u %U %V %w %W %x %y %Y %z %Z %Q %"
for stamp in [0, -1, 1609459200, 1609504496, 1709251200]:
    dt = datetime.datetime.fromtimestamp(stamp, datetime.timezone.utc)
    # Rust UTC formatter 的名稱固定為 GMT；用同名固定時區作為 Python 基線。
    dt = dt.astimezone(datetime.timezone(datetime.timedelta(0), "GMT"))
    add("strftime", fmt, dt.strftime(fmt), stamp=stamp)

for value, digits in [(float("nan"), 0), (float("inf"), 0), (1.25, 309), (-1.25, -309), (1.25, 1), (2.5, 0)]:
    add("round", repr(value), repr(round(value, digits)), digits=digits)

patterns = [
    "(?i-m:a)", "(?a-u:a)", "(?au:a)", "(?L:a)", "(?i-:a)", "(?-i:a)",
    "(?-a:a)", "(?i-i:a)", "(?i", "(?i-", "(?q:a)", "(?i-a:a)", "(?i:a",
    "a(?i)b", "(?i:é)", "(?ai:KİſK)", "(?i:[A-Z]+)", "(?i:[à-ö]+)",
    "(?im-sx:a)", "(?P<a>x)(?(a)y|z)", "(a)?(?(1)b|c)",
    "(?(missing)a|b)", "(?(0)a|b)", "(?(1)a|b)", "(?(١)a|b)", "(?(+1)a|b)",
    "(a)(?(1)x|y|z)", "(a)(?(1)x", "(?P<é>a)(?(é)b|c)", "(?P<1>a)",
    "(?P<a>x)(?P=a)", "(?P<a>x)(?P=missing)", "(?P<é>a)(?P<é>b)",
    r"[\N{LATIN CAPITAL LETTER A}]", r"\N{}", r"\N{NOT A CHARACTER}",
    r"[\x0z]", r"[\u000]", r"[\U00110000]", r"[\8]", r"[\A]", r"[\q]",
    "(?<=a|bc)x", "(?<=(a)\\1)x", "(?<=a{2,3})x", "(?<=a?)x",
    "(?<=a(?(1)b|c))x", "(?<=a(?>b))x", "(?<=a{2}+)x",
    "(?a:\\b\\w+\\B)", "(?u:\\b\\w+\\B)", "(?s:.)", "(?!a)b", "(?=a)a",
    "(a)(?:b)(?P<c>c)", "a{999999999999999999999999}",
    "(?P<bad name>a)", "(?P<bad\tname>a)", "(?P<bad'name>a)", '(^a|b$)',
    "x{0,100001}", "x{0,100001}?", "x{2,100001}", "x{2,100001}?",
    "x{2,100001}+", "(?i)x{2,100001}", "(?i)é{2,100001}",
    "(?a)i{2,100001}", "x{100001}",
    "(?i1:a)", "(?i\\\\a)", "(?-)", "(?-q:a)", "(?-1:a)", "(?-i", "(?-i)",
    "(?t:a)", "(?-t:a)", "(?i-m)", "(?P<a>", "(?P<a>x)(?P=a",
    "(?(name", "(a)(?(1)b)", "(?<=(a)(?(1)b|c))x", "(?<=(a)(?(1)b|cd))x",
    "(?<=(a|b))x", "(?<=a*)x", "(?<=(?:)*)x", "(?<=(?>ab))x",
    "(?<=(?i:ab))x", "(?P<bad\\\\name>a)", "(?P<bad\nname>a)",
    "(?P<bad\rname>a)", "(?P<bad\x01name>a)", "(?P<bad'\"name>a)",
    "(?P<bad\x85name>a)",
    "(?P=", "(?(", "(?()a)", "(?P=)",
    # 零寬度擷取群組的參與狀態，以及 ASCII 大量詞的大小寫邊界。
    "()?", "()??", "(){0}", "(){0}+", "()?+", "(?:()){0,2}",
    "(?<=())x", "(?ai)k{2,100001}",
]
for pattern in patterns:
    try:
        regex = re.compile(pattern)
    except re.error as error:
        add("regex_error", pattern, str(error))
        continue
    except OverflowError as error:
        add("regex_overflow", pattern, str(error))
        continue
    for hay in ["", "abc", "éabcxyz", "Kİſ k\nA", "aabbbc", "axxxzXXx", "aéÉéz"] + (["kKKKk"] if pattern == "(?ai)k{2,100001}" else []):
        match = regex.search(hay)
        positions = [min(1, len(hay)), len(hay)]
        spans = []
        for pos in positions:
            found = regex.search(hay, pos)
            spans.append(None if found is None else [found.start(), found.end()])
        add("regex", pattern, None if match is None else [match.start(), match.end(), match.group(), list(match.groups())], hay=hay, positions=positions, spans=spans)

for host in ["::", "::1", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7", "1::2::3", "1:2:3:4:5:6:7:8:9", "::ffff:192.0.2.1", "::ffff:192.00.2.1", "::ffff:256.1.1.1", "::ffff:1.2.3", "::%eth0", "::1%", "v1.a", "vF.ab", "v1.", "v.a", "12345::1", "1::g", ":1", "1:"]:
    text = f"tcp://[{host}]:42"
    try:
        parsed = urllib.parse.urlsplit(text)
        add("endpoint", text, [parsed.hostname, parsed.port])
    except ValueError as error:
        add("endpoint_error", text, str(error))
for text in ["tcp://[::1]bad:42", "tcp://bad[::1]:42", "tcp://[127.0.0.1]:42", "tcp://exa／mple:42", "tcp://exa＠mple:42", "tcp://[::1", "tcp://::1]:42"]:
    try:
        parsed = urllib.parse.urlsplit(text)
        add("endpoint", text, [parsed.hostname, parsed.port])
    except ValueError as error:
        add("endpoint_error", text, str(error))

for value in [True, False, None, 0, 1, -1, 1.25, [], [1], {}, {"a": 1}, "", "１２", "bad", 10**400, float("nan"), float("inf"), 1e100]:
    for op, convert in [("rpc_int", int), ("rpc_float", float)]:
        try:
            result = convert(value or 7)
        except (ValueError, TypeError, OverflowError) as error:
            result = str(error)
            op += "_error"
        if op == "rpc_int" and not -(1 << 127) <= result < 1 << 127:
            # 唯一不照 Python 的列：Rust 的 RPC 整數參數上限為 128 位元，超出時回錯誤（docs/serialwrap-spec.md 11.2）。
            op, result = "rpc_int_limit", "int too large to convert"
        add(op, json.dumps(value), result)

for text in ['"\u0000\u0001\b\f\n\r\t\\\"中😀"', '"\\ud800"', "1.e2", "1e+", "1e-", "-", "01", "[1,]", '{"a":}', '{"a" 1}', '"\\x00"', '"\\uZZZZ"', "true false", "[-NaN]", "[Infinity,-Infinity,NaN]", "1e-999", "1e999"]:
    try:
        value = json.loads(text)
    except ValueError as error:
        add("json_error", text, str(error))
    else:
        # 孤立 surrogate 的替代字元是既有 RPC 契約；此處只收普通字串。
        if not (isinstance(value, str) and any(0xD800 <= ord(c) <= 0xDFFF for c in value)):
            add("json_dump", text, json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")))

pretty_input = '{"z":[null,true,false,{},[],{"中":"😀","n":1234567890123456789012345678901234567890}],"a":[1.25,NaN,Infinity,-Infinity]}'
for indent in [0, 2, 4]:
    for sort in [False, True]:
        for ascii in [False, True]:
            add("json_pretty", pretty_input, json.dumps(json.loads(pretty_input), indent=indent, sort_keys=sort, ensure_ascii=ascii), indent=indent, sort=sort, ascii=ascii)

Path(__file__).with_name("v053_oracles.json").write_text(json.dumps(rows, ensure_ascii=True, indent=2) + "\n", encoding="utf-8")
print(f"產生 {len(rows)} 筆 Python oracle")
