#!/usr/bin/env python3
"""核對一次 `cargo test` 的 libtest 輸出：每個測試執行檔、每支測試恰好執行一次。

`cargo test` 本身照原命令執行（判定不變），輸出另存成檔；本工具事後：

1. 以 `cargo test --no-run --message-format=json`（相同參數，已建置過，不會重編）取得應執行的測試執行檔集合；
2. 逐一以執行檔的 `--list --format terse` 取得預期的測試名稱（含 ignored）；文件測試以 `cargo test --doc … -- --list` 取得；
3. 與輸出中 `Running …（執行檔）`、`Doc-tests <crate>` 各段的 `test <名稱> ... ok|FAILED|ignored` 逐支比對：漏跑、重複、多出、失敗、
   沒有結果行、執行檔缺少或重複都算失敗，並核對每段的 `test result:` 計數。

用法（輸出須把 stderr 併入 stdout，才能把測試結果歸到執行檔）：

  cargo test --workspace --all-features --no-fail-fast 2>&1 | tee target/ci-cargo/cargo-test.log
  python3 scripts/ci/cargo_coverage.py --log target/ci-cargo/cargo-test.log -- --workspace --all-features
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import Counter
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
_SHOW = 10
_ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_RUNNING = re.compile(r"^\s+Running .+ \((\S.*)\)$")
_DOC = re.compile(r"^\s+Doc-tests (\S+)$")
# libtest 在結果行的名稱後面附上模式（should panic；文件測試的 compile／compile fail），`--list` 不附，比對前去掉。
_TEST = re.compile(r"^test (.*?)(?: - (?:should panic|compile fail|compile))? \.\.\. (ok|FAILED|ignored)(?:,.*)?$")
_RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out")


class CoverageError(ValueError):
    """無法取得預期集合。"""


@dataclass
class Segment:
    """輸出中一個執行檔（或一個 crate 的 doc-tests）的段落。"""

    name: str
    tests: list[tuple[str, str]] = field(default_factory=list)
    totals: list[tuple[int, int, int, int]] = field(default_factory=list)


def parse_log(text: str) -> list[Segment]:
    segments: list[Segment] = []
    for raw in text.splitlines():
        line = _ANSI.sub("", raw).rstrip()
        if match := _RUNNING.match(line):
            segments.append(Segment(match.group(1).replace("\\", "/")))
        elif match := _DOC.match(line):
            segments.append(Segment(f"doc:{match.group(1)}"))
        elif not segments:
            continue
        elif match := _TEST.match(line):
            segments[-1].tests.append((match.group(1), match.group(2)))
        elif match := _RESULT.match(line):
            passed, failed, ignored, _measured, filtered = map(int, match.groups())
            segments[-1].totals.append((passed, failed, ignored, filtered))
    return segments


def _some(items: Sequence[str]) -> str:
    return "、".join(items[:_SHOW]) + (f" …共 {len(items)}" if len(items) > _SHOW else "")


def verify(segments: Sequence[Segment], expected: dict[str, list[str]]) -> tuple[list[str], int]:
    """回傳（問題、核對過的測試數）。`expected`：執行檔相對路徑（或 `doc:<crate>`）→ `--list` 的測試名稱。"""
    problems: list[str] = []
    seen = Counter(segment.name for segment in segments)
    if not expected:
        problems.append("沒有任何測試執行檔")
    missing = [name for name in expected if name not in seen]
    extra = sorted(name for name in seen if name not in expected)
    twice = sorted(name for name, count in seen.items() if count > 1)
    if missing:
        problems.append(f"測試執行檔沒有執行：{_some(missing)}")
    if extra:
        problems.append(f"輸出中有不在預期集合的執行檔：{_some(extra)}")
    if twice:
        problems.append(f"測試執行檔執行超過一次：{_some(twice)}")
    checked = 0
    for segment in segments:
        names = [name for name, _result in segment.tests]
        failed = [name for name, result in segment.tests if result == "FAILED"]
        if failed:
            problems.append(f"{segment.name} 失敗：{_some(failed)}")
        if len(segment.totals) != 1:
            problems.append(f"{segment.name} 的 `test result:` 應恰有一行，實際 {len(segment.totals)} 行（執行檔中途結束或輸出不完整）")
        elif sum(segment.totals[0][:3]) != len(names) or segment.totals[0][3]:
            problems.append(f"{segment.name} 的結果行有 {len(names)} 支，與 `test result:` 的計數 {segment.totals[0]} 不符")
        if segment.name not in expected:
            continue
        wanted, actual = Counter(expected[segment.name]), Counter(names)
        if wanted != actual:
            problems.append(
                f"{segment.name} 的測試與 --list 不同：沒有執行 [{_some(sorted((wanted - actual).elements()))}]，"
                f"多出或重複 [{_some(sorted((actual - wanted).elements()))}]")
        checked += len(names)
    return problems, checked


def _run(argv: Sequence[str], cwd: Path, *, merge_stderr: bool = False) -> str:
    try:
        run = subprocess.run(
            argv, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT if merge_stderr else subprocess.PIPE,
            text=True, encoding="utf-8", errors="replace", timeout=1200, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise CoverageError(f"無法執行 {argv[0]}：{exc}") from exc
    if run.returncode != 0:
        raise CoverageError(f"{' '.join(argv[:3])} 結束碼 {run.returncode}：{(run.stderr or run.stdout)[-2000:]}")
    return run.stdout


def _listed(listing: str) -> list[str]:
    return [name for name, _, kind in (row.rstrip().rpartition(": ") for row in listing.splitlines()) if kind == "test"]


def expected_doctests(cargo_args: Sequence[str], repo: Path) -> dict[str, list[str]]:
    """每個 crate 的文件測試名稱；`Doc-tests <crate>` 標題行在 stderr，須併入同一個輸出才能歸屬。"""
    output = _run(["cargo", "test", "--doc", *cargo_args, "--", "--list", "--format", "terse"], repo, merge_stderr=True)
    blocks: dict[str, list[str]] = {}
    current: list[str] | None = None
    for raw in output.splitlines():
        line = _ANSI.sub("", raw).rstrip()
        if match := _DOC.match(line):
            current = blocks.setdefault(f"doc:{match.group(1)}", [])
        elif current is not None:
            current.extend(_listed(line))
    return blocks


def expected_tests(cargo_args: Sequence[str], repo: Path) -> dict[str, list[str]]:
    expected: dict[str, list[str]] = {}
    for line in _run(["cargo", "test", "--no-run", "--message-format=json", *cargo_args], repo).splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        if record.get("reason") != "compiler-artifact" or not record.get("executable") or not record.get("profile", {}).get("test"):
            continue
        executable = Path(record["executable"])
        # cargo 執行整合／單元測試時的工作目錄是套件根；--list 不執行測試，但仍用同一個目錄。
        listing = _run([str(executable), "--list", "--format", "terse"], Path(record["manifest_path"]).parent)
        expected[executable.relative_to(repo).as_posix() if executable.is_relative_to(repo) else executable.as_posix()] = _listed(listing)
    return expected


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("cargo_args", nargs=argparse.REMAINDER, help="`--` 之後為選取測試的 cargo 參數，須與 cargo test 相同")
    args = parser.parse_args(argv)
    cargo_args = args.cargo_args[1:] if args.cargo_args[:1] == ["--"] else args.cargo_args
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    try:
        segments = parse_log(args.log.read_text(encoding="utf-8", errors="replace"))
        expected = expected_tests(cargo_args, REPO)
        binaries = len(expected)
        expected.update(expected_doctests(cargo_args, REPO))
    except (OSError, ValueError) as exc:
        print(f"::error::cargo 測試核對失敗：{exc}")
        return 1
    problems, checked = verify(segments, expected)
    print(f"cargo：預期 {binaries} 個測試執行檔與 {len(expected) - binaries} 個 crate 的文件測試，共 {sum(map(len, expected.values()))} 支；輸出 {checked} 支")
    for problem in problems:
        print(f"::error::{problem}")
    print("核對通過：每支恰好執行一次" if not problems else f"核對失敗：{len(problems)} 項")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
