"""daemon 配置器的靜態守門（v053 裁決 M1、M3、M4、M5）。

執行期行為由 `crates/sw-pal/src/heap.rs` 的單元測試、`tests/heap_stress.rs` 與 `tests/alloc_fork_safety.rs` 驗證；
這裡擋的是「之後的修改」：發布的執行檔換了配置器、配置器多出開關，或新增會在 fork 後／訊號 handler 內配置記憶體的程式。

M6 量測觸發規格 12.12 的停損（8 路全速 RX 的 CPU 超過 1.1 倍，放寬級距後仍不過），`serialwrapd` 退回系統配置器；
`ProcessHeap` 只由上述兩個專用測試檔宣告。重新啟用要先有新的量測與裁決，屆時改寫本檔的 M1 兩支測試。
"""
from __future__ import annotations

import functools
import importlib.util
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

HEAP = "crates/sw-pal/src/heap.rs"
DAEMON_MAIN = "crates/sw-daemon/src/main.rs"
# 專門驗證配置器的測試檔；其餘測試執行檔維持系統配置器。
ALLOCATOR_TESTS = {"crates/sw-pal/tests/heap_stress.rs", "crates/sw-pal/tests/alloc_fork_safety.rs"}


def _load_lexer():
    spec = importlib.util.spec_from_file_location("check_cfg_boundary", ROOT / "scripts/rust/check_cfg_boundary.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.lex


_lex = _load_lexer()


def _code(text: str) -> str:
    """去掉註解與字串內容後的 Rust 原始碼。"""
    return _lex(text)[1]


@functools.cache
def _rust_sources(*areas: str) -> dict[str, str]:
    files = {}
    for crate in sorted((ROOT / "crates").iterdir()):
        for area in areas:
            for path in sorted((crate / area).rglob("*.rs")):
                files[path.relative_to(ROOT).as_posix()] = _code(path.read_text(encoding="utf-8"))
    assert files, "沒有掃到任何 Rust 原始碼"
    return files


def _toml(path: str) -> dict:
    tomllib = pytest.importorskip("tomllib")
    return tomllib.loads((ROOT / path).read_text(encoding="utf-8"))


# --- M1：停損後沒有任何發布的執行檔換配置器（規格 12.12）-----------------------------------------------------------


def test_no_shipped_binary_replaces_the_allocator():
    declaring = {path for path, code in _rust_sources("src", "tests", "benches", "examples").items()
                 if re.search(r"\bglobal_allocator\b", code)}
    assert declaring == ALLOCATOR_TESTS


def test_daemon_keeps_the_system_allocator():
    code = _code((ROOT / DAEMON_MAIN).read_text(encoding="utf-8"))
    assert re.findall(r"\bglobal_allocator\b|\bProcessHeap\b|\bheap\s*::", code) == []


def test_dlmalloc_is_a_linux_only_dependency_of_sw_pal():
    workspace = _toml("Cargo.toml")
    assert workspace["workspace"]["dependencies"]["dlmalloc"] == {"version": "=0.2.14"}
    assert workspace["profile"]["dev"]["package"]["dlmalloc"] == {"opt-level": 3}
    users = {}
    for manifest in sorted((ROOT / "crates").glob("*/Cargo.toml")):
        parsed = _toml(manifest.relative_to(ROOT).as_posix())
        tables = {"": parsed, **parsed.get("target", {})}
        for target, table in tables.items():
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                if "dlmalloc" in table.get(kind, {}):
                    users[manifest.parent.name, target, kind] = table[kind]["dlmalloc"]
    assert users == {("sw-pal", 'cfg(target_os = "linux")', "dependencies"): {"workspace": True}}


# --- M3、M5：配置路徑不得 panic、沒有開關 -------------------------------------------------------------------------


def _heap_product_code() -> str:
    code = _code((ROOT / HEAP).read_text(encoding="utf-8"))
    for name in ("probe", "tests"):
        code = re.sub(r"#\[cfg\(test\)\]\s*mod %s \{" % name, lambda m: "\x00" + m.group(0), code)
        start = code.index("\x00")
        code = code[:start] + code[_block_end(code, code.index("{", start)):]
    return code


def _block_end(code: str, open_brace: int) -> int:
    pairs = {"{": 1, "}": -1}
    depth = 0
    for index in range(open_brace, len(code)):
        depth += pairs.get(code[index], 0)
        if depth == 0:
            return index + 1
    raise AssertionError("大括號不成對")


def test_heap_paths_cannot_panic():
    code = re.sub(r"const _: \(\) = assert!\([^;]*\);", "", _heap_product_code())
    assert re.findall(r"\b(?:panic|unreachable|todo|unimplemented|(?:debug_)?assert\w*)!|\.(?:unwrap|expect)\(", code) == []
    # dlmalloc 帶大小的介面在 release 也會 assert；持鎖時 panic 就會自鎖。
    assert re.search(r"\.0\s*\.\s*(?!c_)\w+\(", code) is None


def test_heap_has_no_switches():
    code = _heap_product_code()
    assert re.findall(r"\benv\b|\boption_env\b|\bfeature\b|\bgetenv\b|\bmallopt\b", code) == []
    kept = {code[match.start(1):match.end(1)] for match in re.finditer(r"#!?\[cfg\((.*?)\)\]", code)}
    assert {re.sub(r"\x01\d+\x02", "…", predicate) for predicate in kept} == {
        'target_os = "…"', 'not(target_os = "…")', "test"}


# --- M4：fork 之後、exec 之前與非同步訊號 handler 不得配置記憶體 --------------------------------------------------

# 每個檔案允許的站點數。新增或移除時要重新核對：新的 closure／handler 只做 async-signal-safe 的事，
# 並在 `crates/sw-pal/tests/alloc_fork_safety.rs` 加上走過該路徑的案例。
CHILD_AND_SIGNAL_SITES = {
    "crates/sw-pal/src/process/handler_posix.rs": {".pre_exec(": 1, "libc::signal(": 2},
    "crates/sw-pal/src/process/posix.rs": {".pre_exec(": 1},
    "crates/sw-pal/src/process_tunnel/posix.rs": {".pre_exec(": 1},
    "crates/sw-pal/src/sysenv/posix.rs": {".pre_exec(": 1, "libc::sigaction(": 2},
}
SITE = re.compile(
    r"\.\s*(?:pre_exec|before_exec)\s*\("
    r"|\blibc\s*::\s*(?:fork|vfork|forkpty|clone|clone3|posix_spawnp?|signal|sigaction|bsd_signal|pthread_atfork|SYS_\w*(?:fork|clone)\w*)\b\s*\(?"
)
# closure／handler 內可以呼叫的東西；清單外的一律視為可能配置。同檔的函式遞迴檢查其內容。
SAFE_CALLS = {
    "Ok", "Err", "Some",
    "io::Error::last_os_error", "std::io::Error::last_os_error",
    "io::Error::from_raw_os_error", "std::io::Error::from_raw_os_error",
    "std::ptr::null_mut", "std::ptr::addr_of!", "std::ptr::addr_of_mut!", "std::mem::size_of", "std::mem::size_of_val",
    "matches!",
    ".raw_os_error", ".unwrap_or", ".kind", ".as_ptr", ".cast", ".min", ".store",
}
ALLOCATING_LIBC = re.compile(r"libc::(?:\w*alloc\w*|free|strdup|strndup|asprintf|getline|opendir|setenv|putenv|printf|syslog)$")
KEYWORDS = {"if", "while", "for", "match", "return", "loop", "unsafe", "move", "in", "let", "fn"}


def _calls(body: str) -> set[str]:
    body = re.sub(r"#!?\[[^\]]*\]", "", body)
    body = re.sub(r"::\s*<[^;(){}]*?>\s*\(", "(", body)
    found = set()
    for match in re.finditer(r"(\.\s*)?([A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*)\s*(!)?\s*[(\[{]", body):
        method, name, bang = match.groups()
        opener = body[match.end() - 1]
        name = re.sub(r"\s+", "", name)
        if name in KEYWORDS or (opener != "(" and not bang):
            continue
        found.add(("." if method else "") + name + ("!" if bang else ""))
    return found


def _function_body(code: str, name: str) -> str | None:
    match = re.search(r"\bfn\s+%s\s*(?:<[^>]*>)?\s*\(" % re.escape(name), code)
    if match is None:
        return None
    start = code.index("{", match.end())
    return code[start:_block_end(code, start)]


def _closure_body(code: str, call_end: int) -> str:
    """`.pre_exec(` 的引數：直接寫的 closure，或同檔 `let <name> = move || {…}`。"""
    argument = code[call_end:].lstrip()
    named = re.match(r"(\w+)\s*\)", argument)
    start = call_end
    if named:
        declared = re.search(r"\blet\s+%s\s*=\s*(?=(?:move\s*)?\|)" % named.group(1), code)
        assert declared, f"找不到 closure {named.group(1)}"
        start = declared.end()
    assert re.match(r"\s*(?:move\s*)?\|\s*\|", code[start:]), "pre_exec 的引數必須是看得到內容的 closure"
    brace = code.index("{", start)
    return code[brace:_block_end(code, brace)]


def _unsafe_calls(code: str, body: str, sources: dict[str, str]) -> set[str]:
    """`body` 遞迴展開後，不在白名單的呼叫。"""
    pending, seen, bad = [(code, body)], set(), set()
    while pending:
        home, current = pending.pop()
        for call in _calls(current):
            if call in SAFE_CALLS or call in seen:
                continue
            seen.add(call)
            if call.startswith("libc::") and not ALLOCATING_LIBC.match(call):
                continue
            helper = call.lstrip(".").rsplit("::", 1)[-1]
            homes = [home, *(text for path, text in sources.items() if path.startswith("crates/sw-pal/src/process"))]
            found = next(((text, inner) for text in homes if (inner := _function_body(text, helper))), None)
            if found is None:
                bad.add(call)
            else:
                pending.append(found)
    return bad


def test_child_and_signal_code_sites_are_registered():
    sites: dict[str, dict[str, int]] = {}
    for path, code in _rust_sources("src").items():
        for match in SITE.finditer(code):
            name = re.sub(r"\s+", "", match.group(0))
            # `libc::sigaction` 也是型別名稱；只算呼叫。
            if name == "libc::sigaction":
                continue
            sites.setdefault(path, {}).setdefault(name, 0)
            sites[path][name] += 1
    assert sites == CHILD_AND_SIGNAL_SITES
    # 匯入後直接呼叫會躲過上面的比對。
    imported = [path for path, code in _rust_sources("src").items()
                if re.search(r"\buse\s+libc\s*::[^;]*\b(?:\w*fork\w*|clone3?|posix_spawnp?|signal|sigaction|\*)", code)]
    assert imported == []


@pytest.mark.parametrize("path", sorted(CHILD_AND_SIGNAL_SITES))
def test_pre_exec_closures_do_not_allocate(path):
    sources = _rust_sources("src")
    code = sources[path]
    closures = [_closure_body(code, match.end()) for match in re.finditer(r"\.\s*pre_exec\s*\(", code)]
    assert len(closures) == 1
    assert _unsafe_calls(code, closures[0], sources) == set()


def test_signal_handler_does_not_allocate():
    path = "crates/sw-pal/src/sysenv/posix.rs"
    sources = _rust_sources("src")
    # 唯一安裝的非同步 handler；其餘 `libc::signal`／`sigaction` 只還原成預設或先前的狀態。
    assert re.findall(r"sa_sigaction\s*=\s*(\w+)", "\n".join(sources.values())) == ["record_sigint"]
    assert set(re.findall(r"libc::signal\(\s*libc::\w+,\s*([\w:]+)\s*\)", "\n".join(sources.values()))) == {"libc::SIG_DFL"}
    assert _unsafe_calls(sources[path], _function_body(sources[path], "record_sigint"), sources) == set()


@pytest.mark.parametrize("body", [
    "{ let v = vec![0u8; 4]; Ok(()) }",
    "{ helper() }",
    "{ Err(io::Error::new(io::ErrorKind::Other, message)) }",
    "{ let s = name.to_string(); Ok(()) }",
    "{ unsafe { libc::malloc(4) }; Ok(()) }",
    "{ let b = Box::new(1); Ok(()) }",
    "{ log::<u8>(1); Ok(()) }",
])
def test_the_scan_catches_allocating_code(body):
    code = "fn helper() -> io::Result<()> { let s = format!(name); Ok(()) }"
    assert _unsafe_calls(code, body, {}) != set()
