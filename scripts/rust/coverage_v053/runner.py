"""K6 執行端：插樁建置、逐一執行測試 binary、收集計數檔、合併、匯出 lcov 與 manifest。

要點：
- 連續模式（`%c`＋`-runtime-counter-relocation`）：計數寫進 mmap 的計數檔，被 SIGKILL／abort 的子行程、fork 後 exec 前的程式碼
  的計數也留在檔案內；沒有它，子行程計數遺失會讓覆蓋率偏低（行被判未覆蓋，棘輪方向上是「失敗安全」，但數字不真實）。
  Linux 與 Windows 都開（windows-msvc 是否可行由 CI 的自檢回答）。`selfcheck` 以真的 abort 的子行程驗證這件事。
- `LLVM_PROFILE_FILE` 由環境變數繼承給所有子行程（黑箱啟動的 daemon／CLI）；測試若清空子行程環境，計數檔會落在 cwd 的
  `default_*.profraw`，收尾時掃描並併入、同時回報。掃描範圍只有 `crates/` 與本次執行專屬的暫存目錄（測試行程的
  `TMPDIR`／`TEMP`／`TMP`），不掃整個系統暫存目錄，以免撿到別的行程留下的檔案。
- 合併用 `--failure-mode=any`：任何壞檔即失敗，不默默丟掉；空檔視為問題。
- 任何平台的自檢失敗（或未執行）、匯出的 lcov 損壞，都讓 `run_ok` 為假、退出碼非 0。匯出時記下 coverage map 清單
  （檔案 → DA 行數）供判定端核對 lcov 在匯出之後沒有被截掉。
- 任何測試 binary 非 0 結束即量測失敗：不重跑、不放寬，仍跑完其餘 binary 以便一次露出全部失敗。
- 同一時間只執行一個測試 binary。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

from .lcovfile import EXPORT_WARNING_PREFIX, STRAY_PROBLEM_MARK, normalize_path, parse_lcov
from .rustsrc import DEFAULT_CRATES

SELFCHECK_RS = r"""use std::process::Command;

fn parent_only(x: u32) -> u32 {
    x + 1
}

fn child_only(x: u32) -> u32 {
    let a = x * 2;
    a + 1
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let _ = child_only(10);
        std::process::abort();
    }
    let _ = parent_only(1);
    let status = Command::new(&args[0]).arg("child").status().unwrap();
    println!("child aborted: {}", !status.success());
}
"""
SELFCHECK_CHILD_LINES = (7, 8, 9)  # child_only 函式本體（abort 前執行；子行程不會正常結束）


def rustflags(platform: str) -> str:
    """連續模式在 Linux 與 windows-msvc 都需要 runtime counter relocation（目前兩個平台旗標相同）。"""
    return "-C instrument-coverage -C llvm-args=-runtime-counter-relocation"


def profile_env(pool: Path, platform: str) -> dict[str, str]:
    """%m：同一 binary 簽章的行程合併進同一檔；%c：連續模式，被殺的行程計數仍保留。"""
    return {"LLVM_PROFILE_FILE": f"{Path(pool).as_posix()}/%m-%c.profraw"}


# ---------------------------------------------------------------------------------------
# 計畫
# ---------------------------------------------------------------------------------------
@dataclass
class TestBinary:
    __test__ = False  # 不是 pytest 測試類別
    crate: str
    name: str
    path: Path
    ignored_filter: str | None = None
    kind: str = ""
    cwd: Path | None = None


@dataclass
class Plan:
    tests: list[TestBinary] = field(default_factory=list)
    bins: list[TestBinary] = field(default_factory=list)


def plan_binaries(lines) -> Plan:
    plan = Plan()
    seen: set[str] = set()
    for raw in lines:
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            m = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if m.get("reason") != "compiler-artifact" or not m.get("executable"):
            continue
        exe = str(m["executable"])
        if exe in seen:
            continue
        seen.add(exe)
        manifest = Path(m["manifest_path"])
        kinds = m.get("target", {}).get("kind", [])
        b = TestBinary(
            crate=manifest.parent.name,
            name=m["target"]["name"],
            path=Path(exe),
            kind=kinds[0] if kinds else "",
            cwd=manifest.parent,
        )
        if m.get("profile", {}).get("test"):
            plan.tests.append(b)
        elif "bin" in kinds:
            plan.bins.append(b)
    return plan


@dataclass
class BinaryResult:
    name: str
    returncode: int | str
    seconds: float
    passed: int
    failed: int
    log: Path
    phase: str = "tests"
    crate: str = ""


@dataclass
class Outcome:
    results: list[BinaryResult]
    failed: list[BinaryResult]

    @property
    def ok(self) -> bool:
        return not self.failed


def run_all(binaries: list[TestBinary], run_one) -> Outcome:
    """依序（一次只跑一個）執行；非 0 結束記為失敗但繼續跑完其餘；不重跑。"""
    results: list[BinaryResult] = []
    for b in binaries:
        results.append(run_one(b))
    return Outcome(results, [r for r in results if r.returncode != 0])


# ---------------------------------------------------------------------------------------
# 計數檔
# ---------------------------------------------------------------------------------------
@dataclass
class PoolReport:
    good: list[Path]
    empty: list[Path]
    stray: list[Path]
    problems: list[str]


def collect_profraw(pool: Path, stray_roots: list[Path] | None = None) -> PoolReport:
    pool = Path(pool)
    good: list[Path] = []
    empty: list[Path] = []
    for p in sorted(pool.glob("*.profraw")):
        (good if p.stat().st_size > 0 else empty).append(p)
    stray: list[Path] = []
    for root in stray_roots or []:
        for p in sorted(Path(root).rglob("default_*.profraw")):
            if pool in p.parents:
                continue
            stray.append(p)
            (good if p.stat().st_size > 0 else empty).append(p)
    problems = []
    if empty:
        problems.append(f"{len(empty)} 個空的計數檔：{', '.join(p.name for p in empty[:5])}")
    if stray:
        problems.append(
            f"{len(stray)} {STRAY_PROBLEM_MARK}（測試清空了子行程環境？已併入合併）：{', '.join(str(p) for p in stray[:5])}"
        )
    return PoolReport(good, empty, stray, problems)


def merge_command(profdata: Path, list_file: Path, out: Path) -> list[str]:
    return [str(profdata), "merge", "-sparse", "--failure-mode=any", "-f", str(list_file), "-o", str(out)]


def export_command(llvm_cov: Path, profdata: Path, rsp: Path) -> list[str]:
    return [
        str(llvm_cov),
        "export",
        "-format=lcov",
        f"-instr-profile={profdata}",
        r"-ignore-filename-regex=([\\/]\.cargo[\\/]|[\\/]rustc[\\/]|[\\/]\.rustup[\\/]|[\\/]tests[\\/]|[\\/]examples[\\/])",
        f"@{rsp}",
    ]


# ---------------------------------------------------------------------------------------
# 工具與環境
# ---------------------------------------------------------------------------------------
def llvm_tools(rustc: str = "rustc") -> tuple[Path, Path, str]:
    """（llvm-profdata, llvm-cov, host triple）；缺少 llvm-tools-preview 時丟 RuntimeError。"""
    sysroot = subprocess.run([rustc, "--print", "sysroot"], capture_output=True, text=True, check=True).stdout.strip()
    vv = subprocess.run([rustc, "-vV"], capture_output=True, text=True, check=True).stdout
    host = re.search(r"^host: (\S+)", vv, re.M).group(1)  # type: ignore[union-attr]
    exe = ".exe" if "windows" in host else ""
    bindir = Path(sysroot) / "lib" / "rustlib" / host / "bin"
    prof, cov = bindir / f"llvm-profdata{exe}", bindir / f"llvm-cov{exe}"
    if not prof.is_file() or not cov.is_file():
        raise RuntimeError(f"缺少 llvm-tools（找不到 {prof}）；請執行 rustup component add llvm-tools-preview")
    return prof, cov, host


STUBS = ("systemctl", "loginctl", "sudo", "systemd-run", "docker")


def isolated_env(base: dict[str, str], iso: Path) -> dict[str, str]:
    """拋棄式 HOME／XDG 與替身（systemctl 只回應唯讀 show；其餘替身一律失敗並記錄），PATH 去掉 /mnt/*。"""
    env = dict(base)
    cargo_home = env.get("CARGO_HOME") or str(Path.home() / ".cargo")
    rustup_home = env.get("RUSTUP_HOME") or str(Path.home() / ".rustup")
    iso.mkdir(parents=True, exist_ok=True)
    stubs = iso / "stubs"
    stubs.mkdir(exist_ok=True)
    log = iso / "stub-calls.log"
    for name in STUBS:
        p = stubs / name
        if name == "systemctl":
            # 唯讀 `show` 回「單元未啟動」（MainPID=0、ActiveEnterTimestamp 為空），與實際查無此單元的 systemctl 輸出一致；
            # handoff_stop 以前後兩次 `show` 比對監管項狀態，替身失敗會讓它在量測環境必紅。其餘子命令（start／stop／enable…）一律失敗。
            p.write_text(
                f'#!/bin/sh\necho "$(date +%s) {name} $*" >> "{log}"\n'
                'for a in "$@"; do\n'
                '  if [ "$a" = "show" ]; then printf "MainPID=0\\nActiveEnterTimestamp=\\n"; exit 0; fi\n'
                'done\n'
                f'echo "stub: {name} unavailable" >&2\nexit 1\n',
                encoding="utf-8",
            )
        else:
            p.write_text(f'#!/bin/sh\necho "$(date +%s) {name} $*" >> "{log}"\necho "stub: {name} unavailable" >&2\nexit 1\n', encoding="utf-8")
        p.chmod(0o755)
    for d in ("h", "xr", "xc", "xd", "xs", "xk"):
        (iso / d).mkdir(exist_ok=True)
    (iso / "xr").chmod(0o700)
    env.update(
        CARGO_HOME=cargo_home,
        RUSTUP_HOME=rustup_home,
        HOME=str(iso / "h"),
        XDG_RUNTIME_DIR=str(iso / "xr"),
        XDG_CONFIG_HOME=str(iso / "xc"),
        XDG_DATA_HOME=str(iso / "xd"),
        XDG_STATE_HOME=str(iso / "xs"),
        XDG_CACHE_HOME=str(iso / "xk"),
    )
    env.pop("DBUS_SESSION_BUS_ADDRESS", None)
    path = [p for p in env.get("PATH", "").split(os.pathsep) if not p.startswith("/mnt/")]
    env["PATH"] = os.pathsep.join([str(stubs)] + path)
    return env


def _summ(log: Path) -> tuple[int, int]:
    passed = failed = 0
    try:
        for line in log.read_text(errors="replace").splitlines():
            m = re.match(r"test result: \w+\. (\d+) passed; (\d+) failed", line)
            if m:
                passed += int(m.group(1))
                failed += int(m.group(2))
    except OSError:
        pass
    return passed, failed


def run_binary(b: TestBinary, env: dict[str, str], log_dir: Path, *, timeout: int, ignored: str | None, threads: str) -> BinaryResult:
    suffix = f".ign-{ignored}" if ignored else ""
    log = log_dir / f"{b.crate}.{b.kind or 'bin'}.{b.name}{suffix}.log"
    e = dict(env, CARGO_PKG_NAME=b.crate, RUST_BACKTRACE="0", RUST_TEST_THREADS=threads)
    if b.cwd:
        e["CARGO_MANIFEST_DIR"] = str(b.cwd)
    e.pop("RUSTFLAGS", None)
    e.pop("CARGO_ENCODED_RUSTFLAGS", None)
    args = [str(b.path)] + (["--ignored", ignored] if ignored else [])
    t0 = time.time()
    posix = os.name == "posix"
    with open(log, "wb") as f:
        kw = {"process_group": 0} if posix else {"creationflags": getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)}
        p = subprocess.Popen(args, cwd=b.cwd, env=e, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT, **kw)
        try:
            rc: int | str = p.wait(timeout)
        except subprocess.TimeoutExpired:
            if posix:
                os.killpg(p.pid, signal.SIGTERM)
                time.sleep(1)
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            else:
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            p.wait()
            rc = "TIMEOUT"
    passed, failed = _summ(log)
    return BinaryResult(b.name, rc, time.time() - t0, passed, failed, log, "ignored" if ignored else "tests", b.crate)


# ---------------------------------------------------------------------------------------
# 自檢
# ---------------------------------------------------------------------------------------
def selfcheck(workdir: Path, platform: str = "linux") -> tuple[bool, str]:
    """編譯並執行會 abort 子行程的小程式，確認子行程的計數留在計數檔內。回傳（通過, 說明）。"""
    prof, cov, _host = llvm_tools()
    workdir = Path(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    src = workdir / "selfcheck.rs"
    src.write_text(SELFCHECK_RS, encoding="utf-8")
    exe = workdir / ("selfcheck.exe" if platform == "windows" else "selfcheck")
    cmd = ["rustc", *rustflags(platform).split(), str(src), "-o", str(exe)]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        return False, f"自檢程式編譯失敗：{r.stderr.strip()[:300]}"
    pool = workdir / "pool"
    shutil.rmtree(pool, ignore_errors=True)
    pool.mkdir()
    env = dict(os.environ, **profile_env(pool, platform))
    subprocess.run([str(exe)], env=env, capture_output=True, text=True)
    files = [p for p in pool.glob("*.profraw") if p.stat().st_size > 0]
    if not files:
        return False, "自檢沒有產生任何計數檔"
    lst = workdir / "files.txt"
    lst.write_text("\n".join(str(p) for p in files), encoding="utf-8")
    m = subprocess.run(merge_command(prof, lst, workdir / "m.profdata"), capture_output=True, text=True)
    if m.returncode != 0:
        return False, f"自檢合併失敗：{m.stderr.strip()[:300]}"
    ex = subprocess.run(
        [str(cov), "export", "-format=lcov", f"-instr-profile={workdir / 'm.profdata'}", str(exe)], capture_output=True, text=True
    )
    if ex.returncode != 0:
        return False, f"自檢匯出失敗：{ex.stderr.strip()[:300]}"
    counts: dict[int, int] = {}
    for line in ex.stdout.splitlines():
        if line.startswith("DA:"):
            a, b = line[3:].split(",")[:2]
            counts[int(a)] = int(b)
    child = [counts.get(ln, 0) for ln in SELFCHECK_CHILD_LINES]
    if all(c > 0 for c in child):
        return True, f"被 abort 的子行程計數保留（child_only 各行計數 {child}）"
    return False, f"被 abort 的子行程計數遺失（child_only 各行計數 {child}）"


def cmd_selfcheck(args) -> int:
    work = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="swcov-selfcheck-"))
    ok, msg = selfcheck(work, "linux" if os.name == "posix" else "windows")
    print(("自檢通過：" if ok else "自檢失敗：") + msg)
    return 0 if ok else 4


# ---------------------------------------------------------------------------------------
# run
# ---------------------------------------------------------------------------------------
DEFAULT_BIN_TIMEOUT = 900
# 窮舉類單元測試（sw-proto 的 Unicode 名稱表、sw-core 的 WAL 有界讀取等價比對）在 Windows MSVC 插樁
# （opt-level=0）下會超過一般 900 秒單檔時限；opt-level=1 在 Linux 實證會造成 llvm-cov 6307 個函式計數不符與
# 90 行已覆蓋產品碼遺失計數，故維持 opt-level=0，只針對這兩個 lib binary 調高單檔逾時。
SLOW_LIB_TIMEOUTS: dict[tuple[str, str, str], int] = {
    ("sw-proto", "lib", "sw_proto"): 1800,
    ("sw-core", "lib", "sw_core"): 1800,
}


def binary_timeout(b: TestBinary, default_timeout: int) -> int:
    """回傳該測試 binary 的逾時秒數；僅指定的兩個窮舉 lib binary 調高下限，其餘維持預設值。"""
    override = SLOW_LIB_TIMEOUTS.get((b.crate, b.kind, b.name))
    return max(default_timeout, override) if override is not None else default_timeout


def add_run_arguments(p) -> None:
    p.add_argument("--root", default=".")
    p.add_argument("--out", required=True, help="輸出目錄（lcov.info、meta.json、run.tsv、logs/）；必須不存在或為空")
    p.add_argument("--platform", choices=["linux", "windows"], default="linux" if os.name == "posix" else "windows")
    p.add_argument("--package", action="append", dest="packages", help="只建置與量測這些 package（預設整個 workspace）")
    p.add_argument("--crate", action="append", dest="crates", help="納入 lcov 的 crate（預設 K1 的五個）")
    p.add_argument("--ignored-prefix", action="append", default=None, help="另以 `--ignored <前綴>` 再跑一輪（預設 Linux 為 cap_posix_pty__；給空字串關閉）")
    p.add_argument("--threads", default="4", help="RUST_TEST_THREADS（一般輪；ignored 輪固定為 1）。預設 4＝GitHub 託管 runner 的核心數；依賴實時處理速度的測試插樁後仍可能紅燈（目前清單見 docs/rust-coverage-v053.md）")
    p.add_argument("--bin-timeout", type=int, default=DEFAULT_BIN_TIMEOUT, help="單一 binary 逾時秒數（sw-proto／sw-core 的 lib 窮舉測試下限 1800 秒）")
    p.add_argument("--no-isolate", action="store_true", help="不建立拋棄式 HOME／XDG 與替身（不建議）")
    p.add_argument("--skip-selfcheck", action="store_true", help="略過子行程計數自檢（僅開發用；run_ok 為假，judge／gate 拒收）")
    p.add_argument("--allow-dirty", action="store_true", help="允許工作樹不乾淨（結果在 meta 標記 dirty，judge 預設不接受）")


def _git(root: Path, *a: str) -> str:
    return subprocess.run(["git", "-C", str(root), *a], capture_output=True, text=True, check=True).stdout


def _sources(root: Path, crates: tuple[str, ...]) -> dict[str, str]:
    out: dict[str, str] = {}
    for c in crates:
        for p in sorted((root / "crates" / c / "src").rglob("*.rs")):
            out[p.relative_to(root).as_posix()] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out


def cmd_run(args) -> int:
    # 名稱刻意短：測試會在 TMPDIR 底下建 Unix socket，路徑長度有上限（約 108 bytes）
    private_tmp = Path(tempfile.mkdtemp(prefix="swcov-"))
    try:
        return _run(args, private_tmp)
    finally:
        shutil.rmtree(private_tmp, ignore_errors=True)


def _run(args, private_tmp: Path) -> int:  # noqa: C901 - 流程式腳本，逐步印出進度
    root = Path(args.root).resolve()
    out = Path(args.out).resolve()
    platform = args.platform
    crates = tuple(args.crates) if args.crates else DEFAULT_CRATES
    if out.exists() and any(out.iterdir()):
        print(f"輸出目錄 {out} 非空；請換一個新目錄（避免舊計數混入）", file=sys.stderr)
        return 2
    out.mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(exist_ok=True)
    pool = out / "profraw"
    pool.mkdir()
    prof, cov, host = llvm_tools()
    commit = _git(root, "rev-parse", "HEAD").strip()
    dirty = bool(_git(root, "status", "--porcelain").strip())
    if dirty and not args.allow_dirty:
        print("工作樹不乾淨：量測結果會被 judge 拒收；先提交，或加 --allow-dirty 僅作開發用途", file=sys.stderr)
        return 2
    toolchain = subprocess.run(["rustc", "-vV"], capture_output=True, text=True).stdout.splitlines()[0]
    meta: dict = {
        "schema": 1,
        "platform": platform,
        "commit": commit,
        "dirty": dirty,
        "target": host,
        "toolchain": toolchain,
        "rustflags": rustflags(platform),
        "run_ok": False,
        "failed_binaries": [],
        "sources": {},
        "coverage_map": {},
        "selfcheck": {"ok": False, "message": "未執行（--skip-selfcheck）"},
        "problems": [],
    }
    t_start = time.time()
    if not args.skip_selfcheck:
        ok, msg = selfcheck(out / "selfcheck", platform)
        meta["selfcheck"] = {"ok": ok, "message": msg}
        print(("自檢通過：" if ok else "自檢失敗：") + msg, flush=True)
        if not ok:
            meta["problems"].append(f"自檢失敗：{msg}")
            # Linux 直接停；Windows 仍跑完建置與測試（讓 CI 看得到工具鏈能不能跑），但最後 run_ok 為假
            if platform == "linux":
                _write_meta(out, meta)
                return 4
    # ---- 建置 ----
    env = dict(os.environ, RUSTFLAGS=rustflags(platform))
    cmd = ["cargo", "test", "--all-features", "--no-run", "--message-format", "json"]
    cmd += [x for p in args.packages for x in ("-p", p)] if args.packages else ["--workspace"]
    print("建置：" + " ".join(cmd), flush=True)
    t0 = time.time()
    with open(out / "cargo-build.jsonl", "wb") as jf, open(out / "logs" / "build.log", "wb") as ef:
        rc = subprocess.run(cmd, cwd=root, env=env, stdout=jf, stderr=ef).returncode
    meta["build_seconds"] = round(time.time() - t0, 1)
    if rc != 0:
        meta["problems"].append(f"cargo 建置失敗（rc={rc}），見 logs/build.log")
        _write_meta(out, meta)
        print(meta["problems"][-1], file=sys.stderr)
        return 4
    plan = plan_binaries((out / "cargo-build.jsonl").read_text(encoding="utf-8", errors="replace").splitlines())
    print(f"建置完成（{meta['build_seconds']} 秒）：{len(plan.tests)} 個測試 binary、{len(plan.bins)} 個執行檔", flush=True)
    # ---- 執行 ----
    base_env = dict(os.environ)
    run_env = base_env if (args.no_isolate or platform == "windows") else isolated_env(base_env, out / "iso")
    run_env.update(profile_env(pool, platform))
    run_env.update(dict.fromkeys(("TMPDIR", "TEMP", "TMP"), str(private_tmp)))
    prefixes = args.ignored_prefix if args.ignored_prefix is not None else (["cap_posix_pty__"] if platform == "linux" else [])
    prefixes = [x for x in prefixes if x]
    results: list[BinaryResult] = []
    logs = out / "logs"

    def do(b: TestBinary, ignored: str | None) -> BinaryResult:
        threads = "1" if ignored else args.threads
        timeout = args.bin_timeout if ignored else binary_timeout(b, args.bin_timeout)
        r = run_binary(b, run_env, logs, timeout=timeout, ignored=ignored, threads=threads)
        tag = f"{b.crate}::{b.name}" + (f"[--ignored {ignored}]" if ignored else "")
        print(f"  {'OK ' if r.returncode == 0 else 'FAIL'} {tag} rc={r.returncode} {r.seconds:.1f}s passed={r.passed} failed={r.failed}", flush=True)
        return r

    t0 = time.time()
    outcome = run_all(plan.tests, lambda b: do(b, None))
    results += outcome.results
    failed = list(outcome.failed)
    for pre in prefixes:
        o2 = run_all(plan.tests, lambda b, pre=pre: do(b, pre))
        results += o2.results
        failed += o2.failed
    meta["run_seconds"] = round(time.time() - t0, 1)
    meta["failed_binaries"] = [f"{r.crate}::{r.name}[{r.phase}] rc={r.returncode}" for r in failed]
    with open(out / "run.tsv", "w", encoding="utf-8") as f:
        for r in results:
            f.write(f"{r.crate}\t{r.name}\t{r.phase}\t{r.returncode}\t{r.seconds:.1f}\t{r.passed}\t{r.failed}\t{r.log.name}\n")
    # ---- 計數檔 ----
    rep = collect_profraw(pool, [root / "crates", private_tmp])
    meta["problems"].extend(rep.problems)
    meta["profraw"] = {"good": len(rep.good), "empty": len(rep.empty), "stray": len(rep.stray)}
    print(f"計數檔：{len(rep.good)} 個可用、{len(rep.empty)} 個空檔、{len(rep.stray)} 個未歸位", flush=True)
    merged_ok = bool(rep.good)
    if merged_ok:
        lst = out / "profraw.list"
        lst.write_text("\n".join(str(p) for p in rep.good) + "\n", encoding="utf-8")
        t0 = time.time()
        m = subprocess.run(merge_command(prof, lst, out / "merged.profdata"), capture_output=True, text=True)
        (out / "logs" / "merge.log").write_text(m.stdout + m.stderr, encoding="utf-8")
        meta["merge_seconds"] = round(time.time() - t0, 1)
        if m.returncode != 0:
            merged_ok = False
            meta["problems"].append(f"llvm-profdata merge 失敗（rc={m.returncode}）：{m.stderr.strip()[:300]}")
    else:
        meta["problems"].append("沒有任何可用的計數檔")
    # ---- 匯出 ----
    if merged_ok:
        rsp = out / "objects.rsp"
        objs = [b.path for b in plan.tests + plan.bins]
        rsp.write_text("\n".join(f"-object={p}" for p in objs) + "\n", encoding="utf-8")
        t0 = time.time()
        e = subprocess.run(export_command(cov, out / "merged.profdata", rsp), capture_output=True, text=True)
        (out / "logs" / "export.log").write_text(e.stderr, encoding="utf-8")
        meta["export_seconds"] = round(time.time() - t0, 1)
        if e.returncode != 0:
            merged_ok = False
            meta["problems"].append(f"llvm-cov export 失敗（rc={e.returncode}）：{e.stderr.strip()[:300]}")
        else:
            data, stats = parse_lcov(e.stdout, crates)
            meta["lcov"] = {"files": len(data), "lines": sum(len(v) for v in data.values()), **stats}
            if stats["bad_lines"]:
                merged_ok = False
                meta["problems"].append(f"llvm-cov export 的 lcov 損壞：{stats['bad_lines']} 列無法解析（不寫出 lcov.info）")
            else:
                meta["coverage_map"] = {rel: len(lines) for rel, lines in data.items()}
                with open(out / "lcov.info", "w", encoding="utf-8") as f:
                    for rel in sorted(data):
                        f.write(f"SF:{rel}\n")
                        for ln, c in sorted(data[rel].items()):
                            f.write(f"DA:{ln},{c}\n")
                        f.write("end_of_record\n")
            if e.stderr.strip():
                meta["problems"].append(f"{EXPORT_WARNING_PREFIX}（見 logs/export.log；可能有函式與計數不符）")
    meta["sources"] = _sources(root, crates)
    warned = any(p.startswith(EXPORT_WARNING_PREFIX) for p in meta["problems"])
    meta["run_ok"] = bool(meta["selfcheck"]["ok"] and merged_ok and not failed and not rep.empty and not warned)
    meta["total_seconds"] = round(time.time() - t_start, 1)
    _write_meta(out, meta)
    print(f"完成：run_ok={meta['run_ok']}；失敗 binary {len(failed)} 個；輸出 {out}", flush=True)
    for f in meta["failed_binaries"]:
        print(f"  失敗：{f}", flush=True)
    for p in meta["problems"]:
        print(f"  問題：{p}", flush=True)
    return 0 if meta["run_ok"] else 4


def _write_meta(out: Path, meta: dict) -> None:
    (out / "meta.json").write_text(json.dumps(meta, ensure_ascii=False, indent=1, sort_keys=True) + "\n", encoding="utf-8")
