"""Thala cargo-test gate「cargo-unit」的定義檔契約測試。

只讀檔、不啟動任何子行程（本檔也會被 pytest-memory gate 收進去）：
- 定義檔各欄位與 `required_environment` 逐行內容；
- `how_to_execute` 的建置參數恰為 `--locked --all-features --no-fail-fast --tests`（範圍交給 runner 的
  `scope=changed-crates` 決定，不得自帶 `-p`／`--workspace`／`--lib`）；
- `--` 之後只允許成對的 `--skip <名稱>`，名稱集合必須恰好等於本檔的具名對照表 `SKIP_REASONS`（改 skip 清單
  必須同時改這張表，並更新 `docs/thala-gate.md`）；
- 每個 skip 名稱在 `crates/**/*.rs` 中恰好對應一個 `#[test]` 的 `fn` 定義。libtest 的 `--skip` 是子字串比對，
  所以這同時防止「改名後 skip 悄悄失效」與「子字串誤 skip 到其他測試」。

比對邏輯都是本檔的純函式，並各有反例自測（對合成資料，不改動真實定義檔或 crates）。
"""
from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
GATE_ID = "cargo-unit"
DEFINITION = ROOT / ".thala" / "gates" / f"{GATE_ID}.json"
DOC = ROOT / "docs" / "thala-gate.md"
CRATES = ROOT / "crates"

# 欄位順序比照 .thala/gates/pytest-memory.json。
EXPECTED_KEYS = [
    "id", "revision", "how_to_execute", "required_environment",
    "evidence_surfaces", "ship_required", "implementation_paths",
]
EXPECTED_BUILD_ARGS = ["--locked", "--all-features", "--no-fail-fast", "--tests"]
FORBIDDEN_BUILD_ARGS = {"-p", "--package", "--workspace", "--all", "--lib", "--bins", "--exclude"}
EXPECTED_ENV_LINES = [
    "runner=cargo-test",
    "scope=changed-crates",
    "RUSTUP_TOOLCHAIN=1.96.1-x86_64-unknown-linux-gnu",
    "SW_TEST_PYTHON=/opt/serialwrap-gate/venv/bin/python3",
]

# Thala 容器內一定或可能失敗、因而必須 `--skip` 的測試（函式名 → 原因）。PR CI 仍會跑到它們。
# 定義檔的 skip 名稱集合必須與此表逐名相等。
SKIP_REASONS: dict[str, str] = {
    "handoff_then_successor_never_double_held": "需要 CI 先建好的 bundle",
    "default_cli_update_scope_cannot_bypass_foreign_daemon": "需要 CI 先建好的 bundle",
    "uds_mode_0660_baseline": "需要可 chgrp 的附加群組；Thala gate job 會清除附加群組",
    "resolve_tcp_gai_matches_python": "結果取決於外部 DNS 對不存在名稱的回應；gate job 沒有獨立網路 namespace",
    "tcp_refused_and_gai_and_timeout0_match_python": "結果取決於外部 DNS 對不存在名稱的回應；gate job 沒有獨立網路 namespace",
    "non_root_holder_scan_permission_does_not_block_open": "容器內實測失敗（daemon 10 秒內沒有輸出 holder 警告），原因未明；Linux 主機與 CI 會跑",
}


# ---- 純函式（比對邏輯；反例自測直接對它們餵合成資料）----

def split_command(command: str) -> tuple[list[str], list[str], list[str]]:
    """把 `how_to_execute` 以空白切成 (`cargo test` 前綴, 建置參數, `--` 之後的測試參數)。

    `--` 必須恰好出現一次，且命令必須以 `cargo test` 開頭；否則丟 ValueError。
    """
    tokens = command.split()
    if tokens[:2] != ["cargo", "test"]:
        raise ValueError(f"how_to_execute 必須以 `cargo test` 開頭：{command!r}")
    rest = tokens[2:]
    if rest.count("--") != 1:
        raise ValueError(f"`--` 必須恰好出現一次：{command!r}")
    sep = rest.index("--")
    return tokens[:2], rest[:sep], rest[sep + 1:]


def skip_names(test_args: list[str]) -> list[str]:
    """取出 `--` 之後的 `--skip <名稱>`；只接受成對出現，其他任何參數都丟 ValueError。"""
    names: list[str] = []
    index = 0
    while index < len(test_args):
        if test_args[index] != "--skip" or index + 1 >= len(test_args) or test_args[index + 1].startswith("-"):
            raise ValueError(f"`--` 之後只允許成對的 `--skip <名稱>`：{test_args[index:]!r}")
        names.append(test_args[index + 1])
        index += 2
    return names


def skip_set_problems(skips: list[str], table: dict[str, str]) -> list[str]:
    """定義檔的 skip 名稱（含重複）與具名對照表比對；回傳問題清單，空表示一致。"""
    problems: list[str] = []
    duplicated = sorted({name for name in skips if skips.count(name) > 1})
    if duplicated:
        problems.append(f"skip 名稱重複：{duplicated}")
    only_definition = sorted(set(skips) - set(table))
    only_table = sorted(set(table) - set(skips))
    if only_definition:
        problems.append(f"定義檔有、對照表沒有：{only_definition}")
    if only_table:
        problems.append(f"對照表有、定義檔沒有：{only_table}")
    return problems


def env_problems(required_environment: str, expected: list[str]) -> list[str]:
    """`required_environment` 必須逐行恰好等於 expected（含順序；不得有空行、重複鍵或多餘行）。"""
    lines = required_environment.split("\n")
    problems: list[str] = []
    keys = [line.split("=", 1)[0] for line in lines]
    duplicated = sorted({key for key in keys if keys.count(key) > 1})
    if duplicated:
        problems.append(f"鍵重複：{duplicated}")
    if lines != expected:
        problems.append(f"逐行內容不符：{lines!r} != {expected!r}")
    return problems


_FN_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+\"[^\"]*\"\s+)?"
    r"fn\s+([A-Za-z_][A-Za-z0-9_]*)"
)
_TEST_ATTR_RE = re.compile(r"#\[test\]\s*(?://.*)?")
_MAX_ATTR_LINES = 20


def _attributes_above(lines: list[str], fn_index: int) -> list[str]:
    """回傳 `fn` 定義上方連續的屬性（多行屬性合併成一項）；容許其間夾註解行，遇其他行即停止。"""
    attrs: list[str] = []
    cursor = fn_index - 1
    while cursor >= 0:
        stripped = lines[cursor].strip()
        if stripped.startswith("//"):
            cursor -= 1
        elif stripped.startswith("#["):
            attrs.append(stripped)
            cursor -= 1
        elif stripped.endswith("]"):
            # 多行屬性的結尾行（例如 `))]`）：往上找起始行 `#[`，括號配平才算同一個屬性。
            start = cursor
            while start >= 0 and cursor - start < _MAX_ATTR_LINES and not lines[start].strip().startswith("#["):
                start -= 1
            joined = " ".join(part.strip() for part in lines[start:cursor + 1]) if start >= 0 else ""
            if joined.startswith("#[") and joined.count("[") == joined.count("]"):
                attrs.append(joined)
                cursor = start - 1
            else:
                break
        else:
            break
    return attrs


def find_test_fns(name: str, sources: dict[str, str]) -> list[tuple[str, int, str, bool]]:
    """在 sources（路徑 → 原始碼）中找出函式名「包含」name 的所有 `fn` 定義。

    回傳 (路徑, 行號, 函式名, 上方是否有 `#[test]`)。以子字串比對，與 libtest `--skip` 的語意一致。
    """
    found: list[tuple[str, int, str, bool]] = []
    for path in sorted(sources):
        lines = sources[path].splitlines()
        for index, line in enumerate(lines):
            match = _FN_RE.match(line)
            if match is None or name not in match.group(1):
                continue
            has_test = any(_TEST_ATTR_RE.fullmatch(attr) for attr in _attributes_above(lines, index))
            found.append((path, index + 1, match.group(1), has_test))
    return found


def resolution_problems(name: str, sources: dict[str, str]) -> list[str]:
    """skip 名稱必須恰好對應一個帶 `#[test]` 的 `fn`；回傳問題清單，空表示 OK。"""
    found = find_test_fns(name, sources)
    if not found:
        return [f"{name}：crates 內沒有任何函式名包含此名稱（改名後 skip 已失效？）"]
    problems: list[str] = []
    if len(found) > 1:
        where = [f"{path}:{line} fn {fn}" for path, line, fn, _ in found]
        problems.append(f"{name}：子字串會 skip 到 {len(found)} 個函式（應恰好 1 個）：{where}")
    for path, line, fn, has_test in found:
        if not has_test:
            problems.append(f"{name}：{path}:{line} fn {fn} 上方沒有 `#[test]`")
    return problems


def _crate_sources() -> dict[str, str]:
    """讀 crates/**/*.rs（略過任何 target 目錄）；鍵為相對 repo 根的 posix 路徑。"""
    sources: dict[str, str] = {}
    for path in CRATES.rglob("*.rs"):
        relative = path.relative_to(ROOT)
        if "target" in relative.parts:
            continue
        sources[relative.as_posix()] = path.read_text(encoding="utf-8")
    return sources


# ---- fixtures ----

@pytest.fixture(scope="module")
def definition() -> dict:
    return json.loads(DEFINITION.read_text(encoding="utf-8"))


@pytest.fixture(scope="module")
def command_parts(definition) -> tuple[list[str], list[str], list[str]]:
    return split_command(definition["how_to_execute"])


@pytest.fixture(scope="module")
def crate_sources() -> dict[str, str]:
    sources = _crate_sources()
    assert sources, "crates/**/*.rs 一個都讀不到（路徑或 target 排除寫錯？）"
    return sources


# ---- 定義檔欄位 ----

def test_definition_fields(definition):
    assert list(definition) == EXPECTED_KEYS
    assert definition["id"] == GATE_ID == DEFINITION.stem
    assert definition["revision"] == 2
    assert definition["ship_required"] is False
    assert definition["evidence_surfaces"] == ["work_diff", "spec"]
    assert definition["implementation_paths"] == [".thala/gates/cargo-unit.json"]


def test_definition_lives_at_first_level_of_gates_dir():
    assert DEFINITION.parent == ROOT / ".thala" / "gates"
    assert DEFINITION.is_file()


def test_implementation_paths_exist(definition):
    for rel in definition["implementation_paths"]:
        assert (ROOT / rel).exists(), rel


# ---- how_to_execute ----

def test_how_to_execute_is_cargo_test_with_exact_build_args(command_parts):
    prefix, build_args, _ = command_parts
    assert prefix == ["cargo", "test"]
    assert build_args == EXPECTED_BUILD_ARGS


def test_how_to_execute_does_not_pick_scope(command_parts):
    """範圍（哪些 package）由 runner 的 `scope=changed-crates` 決定，定義檔不得自帶。"""
    _, build_args, test_args = command_parts
    for token in [*build_args, *test_args]:
        assert token not in FORBIDDEN_BUILD_ARGS, f"定義檔不得含 {token}"
    assert "--test" not in build_args and "--features" not in build_args


def test_skip_args_are_only_paired_skip_flags(command_parts):
    _, _, test_args = command_parts
    names = skip_names(test_args)  # 有任何非 `--skip <名稱>` 的參數就丟 ValueError
    assert test_args == [token for name in names for token in ("--skip", name)]


def test_skip_names_equal_named_table(command_parts):
    """定義檔 skip 名稱集合必須恰好等於 SKIP_REASONS；改清單必須同時改表。"""
    _, _, test_args = command_parts
    assert skip_set_problems(skip_names(test_args), SKIP_REASONS) == []


def test_skip_reasons_are_documented_in_gate_doc():
    """文件的 cargo-unit 一節要列出每個 skip 名稱與其原因，改表時文件要一併更新。"""
    text = DOC.read_text(encoding="utf-8")
    heading = re.search(r"^## .*cargo-unit.*$", text, re.MULTILINE)
    assert heading is not None, "docs/thala-gate.md 缺少 cargo-unit 一節（`## …cargo-unit…` 標題）"
    section = text[heading.start():]
    for name, reason in SKIP_REASONS.items():
        assert name in section, f"docs/thala-gate.md 的 cargo-unit 一節缺 skip 名稱 {name}"
        assert reason in section, f"docs/thala-gate.md 的 cargo-unit 一節缺 {name} 的原因：{reason}"


# ---- required_environment ----

def test_required_environment_is_exactly_expected_lines(definition):
    assert env_problems(definition["required_environment"], EXPECTED_ENV_LINES) == []
    # 工具鏈名稱必須與 rust-toolchain.toml 釘的版本一致；升版時兩處要一起改。
    channel = re.search(r'^channel = "([^"]+)"$', (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"), re.MULTILINE)
    assert channel is not None, "rust-toolchain.toml 讀不到 channel"
    assert f"RUSTUP_TOOLCHAIN={channel[1]}-x86_64-unknown-linux-gnu" in EXPECTED_ENV_LINES


# ---- 每個 skip 名稱恰好對應一個 #[test] fn ----

@pytest.mark.parametrize("name", sorted(SKIP_REASONS))
def test_skip_name_resolves_to_exactly_one_test_fn(name, crate_sources):
    assert resolution_problems(name, crate_sources) == []


# ---- 反例自測：比對函式對錯誤輸入必須判失敗（用本檔的純函式與合成資料，不動真實定義檔）----

_GOOD_COMMAND = (
    "cargo test --locked --all-features --no-fail-fast --tests -- "
    "--skip alpha_test --skip beta_test"
)


def test_selftest_split_command_accepts_good_command():
    prefix, build_args, test_args = split_command(_GOOD_COMMAND)
    assert prefix == ["cargo", "test"]
    assert build_args == EXPECTED_BUILD_ARGS
    assert skip_names(test_args) == ["alpha_test", "beta_test"]


@pytest.mark.parametrize("command", [
    "cargo build --locked -- --skip a",
    "cargo test --locked --tests",  # 沒有 `--`
    "cargo test --tests -- --skip a -- --skip b",  # 兩個 `--`
])
def test_selftest_split_command_rejects_malformed_command(command):
    with pytest.raises(ValueError):
        split_command(command)


@pytest.mark.parametrize("test_args", [
    ["--skip"],  # 缺名稱
    ["--skip", "--nocapture"],  # 名稱是旗標
    ["--nocapture"],  # 非 skip 參數
    ["--skip", "a", "--test-threads", "1"],  # 夾帶其他參數
    ["a"],  # 沒有 --skip
])
def test_selftest_skip_names_rejects_non_skip_args(test_args):
    with pytest.raises(ValueError):
        skip_names(test_args)


def test_selftest_skip_set_problems_flags_table_with_extra_name():
    table = {"alpha_test": "r1", "beta_test": "r2", "gamma_test": "r3"}  # 對照表多一個
    problems = skip_set_problems(["alpha_test", "beta_test"], table)
    assert problems and any("gamma_test" in p for p in problems)


def test_selftest_skip_set_problems_flags_table_missing_a_name():
    table = {"alpha_test": "r1"}  # 對照表少一個
    problems = skip_set_problems(["alpha_test", "beta_test"], table)
    assert problems and any("beta_test" in p for p in problems)


def test_selftest_skip_set_problems_flags_renamed_name_and_duplicates():
    table = {"alpha_test": "r1", "beta_test": "r2"}
    assert skip_set_problems(["alpha_test", "beta_renamed"], table)  # 定義檔改名但表沒改
    assert skip_set_problems(["alpha_test", "beta_test", "beta_test"], table)  # 重複
    assert skip_set_problems(["alpha_test", "beta_test"], table) == []  # 對照組：一致時為空


def test_selftest_skip_set_problems_flags_the_real_table_with_one_name_added_or_removed():
    """對真實對照表與真實定義檔的 skip 清單做加減：多一個或少一個都必須判失敗。"""
    real = skip_names(split_command(json.loads(DEFINITION.read_text(encoding="utf-8"))["how_to_execute"])[2])
    assert skip_set_problems(real, SKIP_REASONS) == []
    assert skip_set_problems(real, {**SKIP_REASONS, "extra_test_name": "x"})
    trimmed = dict(SKIP_REASONS)
    trimmed.pop(next(iter(trimmed)))
    assert skip_set_problems(real, trimmed)
    assert skip_set_problems([*real, "extra_test_name"], SKIP_REASONS)
    assert skip_set_problems(real[1:], SKIP_REASONS)


@pytest.mark.parametrize("text", [
    "\n".join([EXPECTED_ENV_LINES[0], EXPECTED_ENV_LINES[1], EXPECTED_ENV_LINES[3]]),  # 少一行
    "\n".join([*EXPECTED_ENV_LINES, "EXTRA=1"]),  # 多一行
    "\n".join([*EXPECTED_ENV_LINES, "scope=workspace"]),  # 重複鍵
    "\n".join([EXPECTED_ENV_LINES[0], EXPECTED_ENV_LINES[2], EXPECTED_ENV_LINES[1], EXPECTED_ENV_LINES[3]]),  # 順序不同
    "\n".join(EXPECTED_ENV_LINES) + "\n",  # 結尾多一個換行（空行）
    "\n".join([*EXPECTED_ENV_LINES[:3], "SW_TEST_PYTHON=/usr/bin/python3"]),  # 值不同
])
def test_selftest_env_problems_rejects_bad_environment(text):
    assert env_problems(text, EXPECTED_ENV_LINES)


def test_selftest_env_problems_accepts_expected_environment():
    assert env_problems("\n".join(EXPECTED_ENV_LINES), EXPECTED_ENV_LINES) == []


_GOOD_RS = """\
use std::fmt;

/// 說明
#[cfg(all(
    test,
    unix
))]
// 註解行夾在屬性之間
#[test]
#[ignore = "x"]
fn alpha_test() {}

#[test]
fn unrelated() {}
"""


def test_selftest_resolution_accepts_single_test_fn_with_interleaved_attributes_and_comments():
    assert resolution_problems("alpha_test", {"a.rs": _GOOD_RS}) == []


def test_selftest_resolution_flags_renamed_test():
    """被 skip 的測試改名後，名稱在 crates 內找不到 → 必須判失敗。"""
    problems = resolution_problems("alpha_test", {"a.rs": _GOOD_RS.replace("alpha_test", "alpha_renamed")})
    assert problems and "沒有任何函式名" in problems[0]


def test_selftest_resolution_flags_substring_collision():
    """另一個測試的函式名包含該名稱（libtest 子字串比對會一併 skip）→ 必須判失敗。"""
    extra = "#[test]\nfn alpha_test_but_longer() {}\n"
    problems = resolution_problems("alpha_test", {"a.rs": _GOOD_RS, "b.rs": extra})
    assert problems and "2 個函式" in problems[0]


def test_selftest_resolution_flags_same_file_collision_and_missing_test_attribute():
    only_helper = "fn alpha_test() {}\n"
    assert any("沒有 `#[test]`" in p for p in resolution_problems("alpha_test", {"a.rs": only_helper}))
    # 只有 `#[cfg(test)]`／`#[ignore]` 但沒有 `#[test]` 也不算。
    not_a_test = "#[cfg(test)]\n#[ignore]\nfn alpha_test() {}\n"
    assert resolution_problems("alpha_test", {"a.rs": not_a_test})
    # `#[test]` 與 fn 之間被其他程式碼隔開，不算屬於該 fn。
    separated = "#[test]\nconst X: u8 = 1;\nfn alpha_test() {}\n"
    assert resolution_problems("alpha_test", {"a.rs": separated})
    # 註解掉的定義不算。
    commented = "// #[test]\n// fn alpha_test() {}\n"
    assert resolution_problems("alpha_test", {"a.rs": commented})


def test_selftest_resolution_flags_two_definitions_in_one_file():
    twice = _GOOD_RS + "\n#[test]\nfn nested_alpha_test_helper() {}\n"
    assert resolution_problems("alpha_test", {"a.rs": twice})


def test_selftest_resolution_tolerates_crlf_sources():
    assert resolution_problems("alpha_test", {"a.rs": _GOOD_RS.replace("\n", "\r\n")}) == []
