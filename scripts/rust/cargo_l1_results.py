#!/usr/bin/env python3
"""收集 Cargo/libtest 的逐案結果並輸出 l1-results.v1（P3-T17、R5-F3）。

報告頂層另寫入 `provenance`（schema `cargo-l1-provenance.v1`），供 `register_p4_evidence.py` 核對、不重建：
- 受測 git HEAD 與工作樹乾淨狀態（執行開始與結束各記錄一次，排除 `target/`）；
- `rustc -vV` 的逐字輸出與其 sha256；
- RUSTFLAGS／CARGO_ENCODED_RUSTFLAGS 的設定狀態與 sha256（旗標文字本身不落盤）；
- 每個測試執行檔的路徑、**實際執行前**的 sha256，以及其所含的 nodeid。執行結束後若檔案已改寫或移除，報告即 `finished: false`。
Windows 與 Linux 皆由本收集器產出（`win-test.sh` 呼叫同一支程式），不另寫一份。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Sequence


TEST_LINE = re.compile(r"^test (.*?)(?: - should panic)? \.\.\. (ok|FAILED|ignored)(?:,.*)?$")
LIST_LINE = re.compile(r"^(.+?):\s+test\s*$")
CAPABILITY_TEST = re.compile(r"^cap_([a-z0-9]+(?:_[a-z0-9]+)*)__")
EVIDENCE_INSUFFICIENT_PREFIX = "SW_L1_EVIDENCE_INSUFFICIENT="


def capability_of(name: str) -> str | None:
    """libtest 名稱 → 能力名稱（`cap_<cap>__*`）；以最後一段比對，lib 單元測試帶模組路徑者亦適用（P5 第 6 輪）。"""
    matched = CAPABILITY_TEST.match(name.rsplit("::", 1)[-1])
    return matched.group(1) if matched else None
# 與 `git status` 的守門範圍一致：repo 根（本檔上兩層）。
REPO_ROOT = Path(__file__).resolve().parents[2]
PROVENANCE_SCHEMA = "cargo-l1-provenance.v1"
WINDOWS_TARGET_TRIPLE = "x86_64-pc-windows-gnu"
RUSTFLAGS_ENV = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")
# 清單探測（`--list`／`--ignored --list`）的有界重試，常數與 win-runner.sh 的 probe_retry 相同：最多 4 次，次間睡 2、5、10 s
# （`SW_WIN_PROBE_DELAYS` 可覆寫，僅供測試）。清單探測不執行任何測試、無副作用；實際執行測試的啟動（含 cap run）不重試。
PROBE_DELAYS_S = (2.0, 5.0, 10.0)
PROBE_DELAYS_ENV = "SW_WIN_PROBE_DELAYS"
# 只有「沒有任何 stdout」且結束碼屬啟動失敗類才重試：1＝WSL interop 啟動失敗（rc.2 a2 事故實測的結束碼）、
# 126／127＝timeout 無法啟動／找不到暫存的執行檔（cp 失敗後的 staging 不完整）或 runner 無法 spawn。
# 不含 2（win-runner.sh 自身的 fail-closed 出口：內部探測已重試用盡，或 exe 不存在等確定性錯誤，再重試只會疊加）、
# 101（libtest panic）、124（逾時）、訊號結束（>128）與任何有 stdout 輸出的失敗（真實錯誤）。
PROBE_LAUNCH_FAILURE_RCS = frozenset({1, 126, 127})
PROBE_STDERR_KEEP = 2000


@dataclass
class TargetRun:
    crate: str
    target: str
    executable: str
    collected_names: list[str] = field(default_factory=list)
    ignored_names: set[str] = field(default_factory=set)
    results: list[dict[str, Any]] = field(default_factory=list)
    exit_codes: list[int] = field(default_factory=list)
    # 建置完成後、任何測試執行之前的執行檔 sha256；執行結束後須與磁碟上的檔案相符。
    sha256: str | None = None


def _parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=("linux", "windows"), default="linux")
    parser.add_argument("--runner", help="執行測試 exe 的 runner 路徑")
    parser.add_argument("--list-only", action="store_true", help="只輸出已收集的 nodeid")
    parser.add_argument("--caps", action="append", default=[], help="另執行 ignored 的指定資源測試，可重複")
    parser.add_argument(
        "--caps-only", action="store_true",
        help="只執行 --caps 指定的能力測試（略過預設 run），其餘收集列記為 deselected；必要集合 selector 只選 ignored 能力列時使用",
    )
    parser.add_argument("--timeout", type=float, default=900.0, help="每次測試執行的逾時秒數")
    parser.add_argument("--summary-out", help=argparse.SUPPRESS)
    parser.add_argument("--out", required=True, help="JSON 報告路徑")
    args, cargo_args = parser.parse_known_args(list(argv))
    if cargo_args and cargo_args[0] == "--":
        cargo_args = cargo_args[1:]
    args.cargo_args = cargo_args
    return args


def _json_lines(output: str) -> list[dict[str, Any]]:
    records: list[dict[str, Any]] = []
    for line in output.splitlines():
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(value, dict):
            records.append(value)
    return records


def _test_targets(records: Sequence[dict[str, Any]]) -> list[TargetRun]:
    targets: list[TargetRun] = []
    for record in records:
        if record.get("reason") != "compiler-artifact":
            continue
        target = record.get("target")
        profile = record.get("profile")
        if not isinstance(target, dict) or not isinstance(profile, dict) or profile.get("test") is not True:
            continue
        executable = record.get("executable")
        name = target.get("name")
        crate = _package_name(record.get("package_id"))
        if not isinstance(executable, str) or not isinstance(name, str):
            continue
        if not crate:
            continue
        targets.append(TargetRun(crate=crate, target=name, executable=executable))
    return targets


def _package_name(package_id: object) -> str:
    """從 Cargo 新舊格式 package id 取套件名，不把版本號當 crate 名。"""
    if not isinstance(package_id, str) or not package_id:
        return ""
    if " " in package_id:
        return package_id.split(" ", 1)[0]
    source, _, fragment = package_id.partition("#")
    if "@" in fragment:
        name, _, _version = fragment.partition("@")
        if name:
            return name
    path = source.partition("+")[2] or source
    return path.rstrip("/").rsplit("/", 1)[-1]


def _listed_names(text: str) -> list[str]:
    names: list[str] = []
    for line in text.splitlines():
        matched = LIST_LINE.match(line.strip())
        if matched:
            names.append(matched.group(1))
    return names


def _nodeid(target: TargetRun, name: str) -> str:
    return f"cargo:{target.crate}::{target.target}::{name}"


def _capture_text(value: str | bytes | None) -> str:
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return value or ""


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _sha256_file(path: Path) -> str | None:
    """執行檔的 sha256；檔案缺席或無法讀取回 None（由呼叫端 fail-closed）。"""
    digest = hashlib.sha256()
    try:
        with path.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
    except OSError:
        return None
    return digest.hexdigest()


def _git_state() -> dict[str, Any]:
    """受測原始碼的 revision 與工作樹乾淨狀態（範圍同 register 的髒樹守門：排除 target/）。"""
    try:
        head_proc = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True, encoding="utf-8",
            errors="replace", check=False,
        )
        status_proc = subprocess.run(
            ["git", "status", "--porcelain", "--untracked-files=normal", "--", ".", ":(exclude)target"],
            cwd=REPO_ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace", check=False,
        )
    except OSError:
        return {"head": None, "clean": False}
    head = head_proc.stdout.strip() if head_proc.returncode == 0 else ""
    clean = status_proc.returncode == 0 and not status_proc.stdout.strip()
    return {"head": head or None, "clean": clean}


def _manifest_error(cargo_args: Sequence[str]) -> str | None:
    """拒絕把其他 Cargo workspace 的 binary 與本 repo 的 Git provenance 綁在一起。"""
    root_manifest = (REPO_ROOT / "Cargo.toml").resolve()
    index = 0
    while index < len(cargo_args):
        arg = cargo_args[index]
        raw_path: str | None = None
        if arg == "--manifest-path":
            if index + 1 >= len(cargo_args):
                return "--manifest-path 缺少路徑"
            index += 1
            raw_path = cargo_args[index]
        elif arg.startswith("--manifest-path="):
            raw_path = arg.partition("=")[2]
        if raw_path is not None:
            candidate = Path(raw_path)
            if not candidate.is_absolute():
                candidate = REPO_ROOT / candidate
            try:
                manifest = candidate.resolve(strict=True)
            except OSError:
                return f"Cargo manifest 不存在或不可讀：{raw_path!r}"
            if manifest != root_manifest:
                return f"拒絕 repo 外 Cargo manifest：{manifest}（預期 {root_manifest}）"
        index += 1
    return None


def _toolchain() -> dict[str, Any]:
    """`rustc -vV` 的逐字輸出與摘要；無法取得時記錄原因（register 會拒收）。"""
    rustc = os.environ.get("RUSTC") or shutil.which("rustc") or "rustc"
    try:
        proc = subprocess.run(
            [rustc, "-vV"], cwd=REPO_ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace",
            check=False, timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"rustc_vv": None, "rustc_vv_sha256": None, "error": type(exc).__name__}
    if proc.returncode != 0 or not proc.stdout.strip():
        detail = " ".join((proc.stderr or "").split())[-300:]
        return {"rustc_vv": None, "rustc_vv_sha256": None, "error": f"rustc -vV rc={proc.returncode}：{detail or '沒有 stderr'}"}
    return {"rustc_vv": proc.stdout, "rustc_vv_sha256": _sha256_text(proc.stdout), "error": None}


def _rustflags_summary() -> dict[str, Any]:
    """RUSTFLAGS 摘要：記錄是否設定與其 sha256；旗標文字本身不寫入報告。

    注意：`.cargo/config.toml` 內的 rustflags 不在此摘要內；實際建出的執行檔以 sha256 綁定，為真正的受測依據。
    """
    summary: dict[str, Any] = {}
    for name in RUSTFLAGS_ENV:
        value = os.environ.get(name)
        summary[name] = {"set": value is not None, "sha256": None if value is None else _sha256_text(value)}
    return summary


def _provenance(
    args: argparse.Namespace,
    git_start: dict[str, Any],
    toolchain: dict[str, Any],
    rustflags: dict[str, Any],
    targets: Sequence[TargetRun],
    probe_failures: Sequence[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """組出 `cargo-l1-provenance.v1`；`git.end` 於呼叫當下重新取得，故須在所有測試執行之後呼叫。"""
    return {
        "schema": PROVENANCE_SCHEMA,
        "platform": args.platform,
        "build_target": WINDOWS_TARGET_TRIPLE if args.platform == "windows" else None,
        "git": {"head": git_start["head"], "clean": git_start["clean"], "end": _git_state()},
        "toolchain": toolchain,
        "rustflags": rustflags,
        # 清單探測每一次失敗的紀錄（含已重試成功者）；空陣列＝所有探測一次成功。重試成功與否另以報告 finished 為準。
        "list_probe_failures": list(probe_failures or []),
        "executables": [
            {
                "crate": target.crate,
                "target": target.target,
                "path": str(Path(target.executable).resolve()),
                "sha256": target.sha256,
                "nodeids": [_nodeid(target, name) for name in target.collected_names],
            }
            for target in targets
        ],
    }


def _run(argv: list[str], timeout_s: float) -> tuple[int, str, str, bool]:
    try:
        proc = subprocess.run(
            argv,
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_s,
            check=False,
        )
        return_code = proc.returncode if proc.returncode >= 0 else 128 - proc.returncode
        complete = proc.returncode >= 0 and proc.returncode != 124
        return return_code, proc.stdout or "", proc.stderr or "", complete
    except subprocess.TimeoutExpired as exc:
        return 124, _capture_text(exc.stdout), _capture_text(exc.stderr), False
    except OSError as exc:
        return 127, "", str(exc), False


def _probe_delays() -> list[float]:
    raw = os.environ.get(PROBE_DELAYS_ENV)
    if raw is None:
        return list(PROBE_DELAYS_S)
    try:
        return [float(item) for item in raw.split()]
    except ValueError:
        return list(PROBE_DELAYS_S)


def _is_probe_launch_failure(rc: int, stdout: str) -> bool:
    return rc in PROBE_LAUNCH_FAILURE_RCS and not stdout.strip()


def _list_probe(
    runner_argv: list[str], flags: list[str], timeout_s: float, target: TargetRun, probe: str, failures: list[dict[str, Any]]
) -> tuple[int, str, str, bool]:
    """清單探測（不執行任何測試）：啟動失敗類（見 PROBE_LAUNCH_FAILURE_RCS，且無 stdout）才有界重試；
    每次失敗（含最後一次）都記入 `failures` 並印到 stderr，用盡仍失敗即回傳最後一次的結果（呼叫端維持 fail-closed）。"""
    delays = _probe_delays()
    attempt = 1
    while True:
        rc, stdout, stderr, complete = _run(runner_argv + flags, timeout_s)
        if rc == 0 and complete:
            return rc, stdout, stderr, complete
        retry = attempt <= len(delays) and _is_probe_launch_failure(rc, stdout)
        failures.append(
            {
                "crate": target.crate,
                "target": target.target,
                "probe": probe,
                "attempt": attempt,
                "rc": rc,
                "complete": complete,
                "stdout_empty": not stdout.strip(),
                "stderr": stderr[-PROBE_STDERR_KEEP:],
                "retried": retry,
            }
        )
        print(
            f"cargo_l1_results.py: {target.crate}-{target.target} 清單探測（{probe}）第 {attempt} 次失敗 rc={rc}；"
            + ("將重試" if retry else "不重試")
            + (f"；stderr={stderr[-PROBE_STDERR_KEEP:]!r}" if stderr else ""),
            file=sys.stderr,
        )
        if not retry:
            return rc, stdout, stderr, complete
        time.sleep(delays[attempt - 1])
        attempt += 1


def _parse_results(text: str, target: TargetRun) -> list[dict[str, Any]]:
    parsed: list[dict[str, Any]] = []
    evidence_insufficient = {
        line.removeprefix(EVIDENCE_INSUFFICIENT_PREFIX).strip()
        for line in text.splitlines()
        if line.startswith(EVIDENCE_INSUFFICIENT_PREFIX)
    }
    # 結果行只採計第一個 `failures:` 段之前：失敗段內是 panic 訊息，可能內嵌子行程的 libtest stdout
    # （例如以自身執行檔重跑單一測試的子行程模式），其中的 `test … FAILED／ok` 不是本次執行的結果。
    # 能力不足標記仍掃描全文（見上）。
    for line in text.splitlines():
        if _FAILURES_HEAD.match(line.strip()):
            break
        matched = TEST_LINE.match(line.strip())
        if not matched:
            continue
        name, status = matched.groups()
        if status == "ok":
            if name in evidence_insufficient and capability_of(name) is not None:
                outcome = "skipped"
                skip_kind = "capability"
            else:
                outcome = "passed"
                skip_kind = None
        elif status == "FAILED":
            outcome = "failed"
            skip_kind = None
        else:
            outcome = "skipped"
            skip_kind = "capability" if capability_of(name) else "other"
        parsed.append(
            {
                "nodeid": _nodeid(target, name),
                "outcome": outcome,
                "skip_kind": skip_kind,
                "phases": {
                    "setup": "passed",
                    "call": outcome,
                    "teardown": "passed",
                },
            }
        )
    return parsed


_FAILURES_HEAD = re.compile(r"^failures:\s*$")


def _failures_section(stdout: str) -> str:
    """libtest stdout 的失敗段（第一個 `failures:` 起到結尾）；沒有即回空字串。"""
    lines = stdout.splitlines()
    for index, line in enumerate(lines):
        if _FAILURES_HEAD.match(line.strip()):
            return "\n".join(lines[index:]) + "\n"
    return ""


def _keep_failure_output(out_path: Path, target: TargetRun, label: str, rc: int, stdout: str, stderr: str) -> None:
    """P5 第 7 輪：測試執行失敗（rc≠0）時，把 libtest stdout 的失敗段（panic 訊息）轉印到 stderr（gate log 可見），
    並把完整 stdout／stderr 存到 `<報告>.failures/<crate>-<target>[-<label>].{stdout,stderr}.txt`。報告內容不變。"""
    if rc == 0:
        return
    tag = f"{target.crate}-{target.target}" + (f"-{label}" if label else "")
    section = _failures_section(stdout)
    print(f"cargo_l1_results.py: {tag} 結束碼 {rc}；失敗段：\n{section or '(stdout 無 failures 段)'}", file=sys.stderr, end="")
    keep = out_path.parent / f"{out_path.name}.failures"
    keep.mkdir(parents=True, exist_ok=True)
    safe = re.sub(r"[^A-Za-z0-9._-]+", "_", tag)
    (keep / f"{safe}.stdout.txt").write_text(stdout, encoding="utf-8")
    (keep / f"{safe}.stderr.txt").write_text(stderr, encoding="utf-8")


def _read_report(path: str, value: dict[str, Any]) -> None:
    output = Path(path)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")


def main(argv: Sequence[str] | None = None) -> int:
    args = _parse_args(sys.argv[1:] if argv is None else argv)
    out_path = Path(args.out)
    if args.caps_only and not args.caps:
        print("cargo_l1_results.py: --caps-only 須至少指定一個 --caps", file=sys.stderr)
        return 2
    manifest_error = _manifest_error(args.cargo_args)
    if manifest_error is not None:
        print(f"cargo_l1_results.py: {manifest_error}", file=sys.stderr)
        return 2
    cargo = shutil.which("cargo")
    if cargo is None:
        print("cargo_l1_results.py: cargo 不存在，證據不足", file=sys.stderr)
        return 2

    # 受測 revision 與工具鏈於建置前記錄：描述的是即將被建置的原始碼與環境。
    git_start = _git_state()
    toolchain = _toolchain()
    rustflags = _rustflags_summary()

    build_argv = [cargo, "test", "--no-run", "--message-format=json"]
    if args.platform == "windows":
        build_argv.extend(["--target", WINDOWS_TARGET_TRIPLE])
    build_argv.extend(args.cargo_args)
    build_rc, build_stdout, build_stderr, build_complete = _run(build_argv, args.timeout)
    targets = _test_targets(_json_lines(build_stdout))
    # 建置完成、任何測試執行之前記下每個執行檔的 sha256；執行結束後須與磁碟上的檔案相符（見下方）。
    for target in targets:
        target.sha256 = _sha256_file(Path(target.executable))
    collected: list[str] = []
    probe_failures: list[dict[str, Any]] = []
    finished = build_rc == 0 and build_complete and bool(targets) and all(t.sha256 for t in targets)
    exit_code = build_rc

    if build_rc != 0 or not build_complete or not targets:
        if not targets and build_rc == 0:
            exit_code = 1
            build_stderr += "\nCargo 沒有產生測試 executable，證據不足。"
        if args.list_only:
            _read_report(args.out, {"collected": [], "ignored": []})
        else:
            _read_report(
                args.out,
                {
                    "schema_version": 2,
                    "format": "l1-results.v1",
                    "runner": "cargo",
                    "platform": args.platform,
                    "argv": args.cargo_args,
                    "markexpr": "",
                    "counts": {"all": {"passed": 0, "failed": 0, "skipped": 0}},
                    "resources": {},
                    "uart_kind": "native",
                    "not_collected_platform": [],
                    "collected": [],
                    "deselected": [],
                    "results": [],
                    "exit_code": exit_code,
                    "finished": False,
                    "core_portable_platform_skips": [],
                    "provenance": _provenance(args, git_start, toolchain, rustflags, targets, probe_failures),
                    "deployed_content": None,
                },
            )
        if build_stderr:
            print(build_stderr, file=sys.stderr, end="" if build_stderr.endswith("\n") else "\n")
        return exit_code or 1

    for target in targets:
        runner_argv = [args.runner, target.executable] if args.runner else [target.executable]
        list_rc, list_stdout, list_stderr, list_complete = _list_probe(
            runner_argv, ["--list", "--format", "terse"], args.timeout, target, "list", probe_failures
        )
        ignored_rc, ignored_stdout, ignored_stderr, ignored_complete = _list_probe(
            runner_argv, ["--ignored", "--list", "--format", "terse"], args.timeout, target, "ignored-list", probe_failures
        )
        if list_rc != 0 or ignored_rc != 0 or not list_complete or not ignored_complete:
            finished = False
            failure = list_rc or ignored_rc or 124
            exit_code = max(exit_code, failure)
            if list_stderr or ignored_stderr:
                print(list_stderr + ignored_stderr, file=sys.stderr, end="")
            # 一個 test executable 無法收集時，整份 L1 已不完整；停止反覆呼叫同一個失效 runner。
            break

        all_names = _listed_names(list_stdout)
        ignored_names = _listed_names(ignored_stdout)
        target.ignored_names = set(ignored_names)
        target.collected_names = list(all_names)
        for name in ignored_names:
            if name not in target.collected_names:
                target.collected_names.append(name)
        collected.extend(_nodeid(target, name) for name in target.collected_names)

    if args.list_only:
        # plan 04 Task 17：--list-only 輸出每個收集到的測試，ignored 與 cap_* 皆保留，
        # 使 regen_lock 不會把既有 ignored／cap_* 列誤判為移除。任何排除須在 freeze 輸入之外明示處理，不得經由此處縮小分母。
        # OD-24：另附 ignored 名單（⊆ collected），供 regen_lock --l1-add-only 在「新增」時排除 #[ignore] 列。
        ignored = [
            _nodeid(target, name)
            for target in targets
            for name in target.collected_names
            if name in target.ignored_names
        ]
        _read_report(args.out, {"collected": collected, "ignored": ignored})
        return 0 if finished else 1

    summaries: list[dict[str, Any]] = []
    for target in targets:
        if not target.collected_names:
            continue
        runner_argv = [args.runner, target.executable] if args.runner else [target.executable]
        available_caps = {cap for name in target.ignored_names if (cap := capability_of(name)) is not None}
        selected_caps = [cap for cap in args.caps if cap in available_caps]
        if args.caps_only and not selected_caps:
            continue                     # sol P5-54dd588-2：--caps-only 時不含所選能力的執行檔不執行（其收集列記 deselected）
        if not args.caps_only:
            run_rc, run_stdout, run_stderr, run_complete = _run(runner_argv, args.timeout)
            target.exit_codes.append(run_rc)
            if not run_complete:
                finished = False
            if run_stderr:
                print(run_stderr, file=sys.stderr, end="" if run_stderr.endswith("\n") else "\n")
            _keep_failure_output(out_path, target, "", run_rc, run_stdout, run_stderr)
            target.results = _parse_results(run_stdout, target)

        for cap in selected_caps:
            # P5 第 7 輪：能力測試以單執行緒執行。同執行檔平行測試 fork 子行程時，子行程在 exec 前暫時持有父行程全部 fd
            # 的複本（含 CLOEXEC 者），會被其他測試的 /proc holder 掃描看成外部 holder（cap_posix_pty__* 並行間歇 Held）。
            cap_rc, cap_stdout, cap_stderr, cap_complete = _run(
                runner_argv + ["--ignored", f"cap_{cap}__", "--test-threads=1"], args.timeout
            )
            target.exit_codes.append(cap_rc)
            if not cap_complete:
                finished = False
            if cap_stderr:
                print(cap_stderr, file=sys.stderr, end="" if cap_stderr.endswith("\n") else "\n")
            _keep_failure_output(out_path, target, f"cap_{cap}", cap_rc, cap_stdout, cap_stderr)
            cap_results = _parse_results(cap_stdout + "\n" + cap_stderr, target)
            for result in cap_results:
                if result["outcome"] == "skipped" and result["skip_kind"] == "capability":
                    print(f"證據不足：capability 測試略過：{result['nodeid']}")
            replaced = {row["nodeid"]: row for row in cap_results}
            target.results = [replaced.get(row["nodeid"], row) for row in target.results]
            known = {row["nodeid"] for row in target.results}
            target.results.extend(row for row in cap_results if row["nodeid"] not in known)

        exit_code = max([exit_code, *target.exit_codes])
        counts = {"passed": 0, "failed": 0, "ignored": 0}
        for result in target.results:
            if result["outcome"] == "passed":
                counts["passed"] += 1
            elif result["outcome"] == "failed":
                counts["failed"] += 1
            else:
                counts["ignored"] += 1
        summaries.append(
            {
                "exe": target.executable,
                "caps": selected_caps,
                **counts,
                "exit": max(target.exit_codes, default=1),
            }
        )

    # 執行結束後重新核對執行檔：若測試執行期間被改寫、重建或移除，報告即不完整，不得作為該 binary 的證據。
    changed = [target.executable for target in targets if _sha256_file(Path(target.executable)) != target.sha256]
    if changed:
        finished = False
        print(f"cargo_l1_results.py: 測試執行檔於執行期間被改寫或移除，拒絕視為完整證據：{changed}", file=sys.stderr)

    results = [row for target in targets for row in target.results]
    # sol P5-54dd588-2：--caps-only 只執行能力測試；未執行的收集列記為 deselected（結果與收集一致，l1_judge 規則 8），
    # 必要集合若含這些列即判 deselected required（不得當成已執行）。預設模式不 deselect 任何列。
    deselected: list[str] = []
    if args.caps_only:
        ran = {row["nodeid"] for row in results}
        deselected = [nodeid for nodeid in collected if nodeid not in ran]
    tally = {"passed": 0, "failed": 0, "skipped": 0}
    for result in results:
        outcome = result["outcome"]
        if outcome in tally:
            tally[outcome] += 1
        elif outcome in ("xfailed", "xpassed"):
            tally["failed" if outcome == "xpassed" else "skipped"] += 1
    report = {
        "schema_version": 2,
        "format": "l1-results.v1",
        "runner": "cargo",
        "platform": args.platform,
        "argv": args.cargo_args,
        "markexpr": "",
        "counts": {"all": tally},
        "resources": {},
        "uart_kind": "native",
        "not_collected_platform": [],
        "collected": collected,
        "deselected": deselected,
        "results": results,
        "exit_code": exit_code,
        "finished": finished,
        "core_portable_platform_skips": [],
        "provenance": _provenance(args, git_start, toolchain, rustflags, targets, probe_failures),
        "deployed_content": None,
    }
    _read_report(args.out, report)
    if args.summary_out:
        available_caps = {
            cap for target in targets for name in target.ignored_names if (cap := capability_of(name)) is not None
        }
        evidence_insufficient = {
            matched.group(1)
            for result in results
            if result["outcome"] == "skipped" and result["skip_kind"] == "capability"
            for matched in [CAPABILITY_TEST.match(result["nodeid"].rsplit("::", 1)[-1])]
            if matched is not None
        }
        evidence_insufficient.update(set(args.caps) - available_caps)
        _read_report(
            args.summary_out,
            {
                "exes": summaries,
                "evidence_insufficient": sorted(evidence_insufficient),
            },
        )
    return 0 if finished and exit_code == 0 and summaries else (exit_code or 1)


if __name__ == "__main__":
    raise SystemExit(main())
