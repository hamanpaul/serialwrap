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

import json
import math
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

from .lcovfile import EXPORT_WARNING_PREFIX, STRAY_PROBLEM_MARK, normalize_path, parse_lcov
from .rustsrc import DEFAULT_CRATES, source_sha256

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

# 外部相依（.cargo/registry，不在 K1 分母內）不插樁且以 opt-level=3 編譯；工作區五個 crate 透過
# RUSTC_WORKSPACE_WRAPPER 維持 opt-level=0 並加上連續模式覆蓋率插樁（避免 opt-level=1 造成函式計數不符）。
EXTERNAL_DEPS_OPT_LEVEL = 3

# 覆蓋率量測執行期設給測試 binary 的環境變數（2026-12-25 編排者裁決 1／T9）；一般 CI 不設。
COVERAGE_INSTRUMENTED_ENV = "SW_COVERAGE_INSTRUMENTED"

_WORKSPACE_WRAPPER_TEMPLATE = r"""use std::env;
use std::process::{{Command, exit}};

fn main() {{
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {{
        exit(2);
    }}
    let rustc = &args[0];
    let rest = &args[1..];
    // Cargo 會經由 RUSTC_WORKSPACE_WRAPPER 呼叫 `rustc -vV` 與 `--print=...` 探測；
    // 只在實際編譯工作區 crate（排除 build script 與 proc-macro）時加上插樁旗標。
    let is_probe = rest
        .iter()
        .any(|a| a == "-vV" || a == "--version" || a == "--print" || a.starts_with("--print="));
    let is_build_script = rest
        .windows(2)
        .any(|w| w[0] == "--crate-name" && w[1] == "build_script_build");
    let is_proc_macro = rest.iter().any(|a| a == "--crate-type=proc-macro")
        || rest
            .windows(2)
            .any(|w| w[0] == "--crate-type" && w[1] == "proc-macro");
    let has_target = rest
        .iter()
        .any(|a| a == "--crate-name" || a.starts_with("@"));
    let mut cmd = Command::new(rustc);
    cmd.args(rest);
    if has_target && !is_probe && !is_build_script && !is_proc_macro {{
{flag_lines}
    }}
    match cmd.status() {{
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(err) => {{
            eprintln!("ws-cov-wrap 啟動 rustc 失敗：{{err}}");
            exit(1);
        }}
    }}
}}
"""


def rustflags(platform: str) -> str:
    """連續模式在 Linux 與 windows-msvc 都需要 runtime counter relocation（目前兩個平台旗標相同）。"""
    return "-C instrument-coverage -C llvm-args=-runtime-counter-relocation"


def workspace_wrapper_source(platform: str) -> str:
    """由 rustflags(platform) 單一事實來源產生 RUSTC_WORKSPACE_WRAPPER 原始碼。"""
    tokens = shlex.split(rustflags(platform))
    flag_lines = "\n".join(f"        cmd.arg({json.dumps(tok)});" for tok in tokens)
    return _WORKSPACE_WRAPPER_TEMPLATE.format(flag_lines=flag_lines)


WORKSPACE_WRAPPER_RS = workspace_wrapper_source("linux")


def build_workspace_wrapper(workdir: Path, platform: str, *, timeout: float = 120) -> Path:
    """編譯供 RUSTC_WORKSPACE_WRAPPER 使用的原生小執行檔（只對工作區 crate 加插樁旗標）。"""
    workdir = Path(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    src = workdir / "ws_cov_wrap.rs"
    src.write_text(workspace_wrapper_source(platform), encoding="utf-8")
    exe = workdir / ("ws-cov-wrap.exe" if platform == "windows" else "ws-cov-wrap")
    r = subprocess.run(["rustc", "-O", str(src), "-o", str(exe)], capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(f"工作區插樁包裝程式編譯失敗：{r.stderr.strip()[:300]}")
    return exe


def build_invocation(
    wrapper_exe: Path,
    packages: list[str] | None = None,
    base_env: dict[str, str] | None = None,
) -> tuple[dict[str, str], list[str]]:
    """組出插樁建置的環境與 cargo 命令（工作區經 wrapper 以 opt-level=0 插樁，外部相依不插樁且 opt-level=3）。"""
    env = dict(os.environ if base_env is None else base_env)
    env.pop("RUSTFLAGS", None)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env["RUSTC_WORKSPACE_WRAPPER"] = str(wrapper_exe)
    cmd = [
        "cargo",
        "test",
        "--all-features",
        "--no-run",
        "--message-format",
        "json",
        "--config",
        f'profile.dev.package."*".opt-level={EXTERNAL_DEPS_OPT_LEVEL}',
    ]
    cmd += [x for p in packages for x in ("-p", p)] if packages else ["--workspace"]
    return env, cmd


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
def llvm_tools(rustc: str = "rustc", *, deadline: float | None = None) -> tuple[Path, Path, str]:
    """（llvm-profdata, llvm-cov, host triple）；缺少 llvm-tools-preview 時丟 RuntimeError。"""
    def timeout():
        return max(0.001, deadline - time.monotonic()) if deadline is not None else 120

    sysroot = subprocess.run([rustc, "--print", "sysroot"], capture_output=True, text=True, check=True, timeout=timeout()).stdout.strip()
    vv = subprocess.run([rustc, "-vV"], capture_output=True, text=True, check=True, timeout=timeout()).stdout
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


def pinned_toolchain() -> str:
    """repo 根目錄 `rust-toolchain.toml` 釘住的 channel。"""
    text = (Path(__file__).resolve().parents[3] / "rust-toolchain.toml").read_text(encoding="utf-8")
    m = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', text)
    if m is None:
        raise RuntimeError("rust-toolchain.toml 缺少 channel")
    return m.group(1)


def binary_env(env: dict[str, str], b: TestBinary, *, threads: str) -> dict[str, str]:
    """組出單一測試 binary 的執行環境（帶覆蓋率量測標記並清除建置期旗標）。"""
    e = dict(
        env,
        CARGO_PKG_NAME=b.crate,
        RUST_BACKTRACE="0",
        RUST_TEST_THREADS=threads,
        **{COVERAGE_INSTRUMENTED_ENV: "1"},
    )
    if b.cwd:
        e["CARGO_MANIFEST_DIR"] = str(b.cwd)
    e.pop("RUSTFLAGS", None)
    e.pop("CARGO_ENCODED_RUSTFLAGS", None)
    e.pop("RUSTC_WORKSPACE_WRAPPER", None)
    # 比照 `cargo test`：指定 repo 釘住的工具鏈。少了它，測試內的巢狀 cargo 會依相依套件自帶的 rust-toolchain.toml
    # （proc-macro2、quote 要求 rust-src）各自並行補裝元件而互相衝突。
    e.setdefault("RUSTUP_TOOLCHAIN", pinned_toolchain())
    return e


# T9 覆蓋率量測模式下須在通過案例的 CI log 中保留延遲摘要（p50／p95／p99／max；V053-e4151c9-2），
# 只對這個 binary 啟用 libtest `--show-output`。
SHOW_OUTPUT_BINARIES: frozenset[tuple[str, str, str]] = frozenset({
    ("sw-core", "test", "console_echo_latency"),
})


def binary_args(b: TestBinary, *, ignored: str | None) -> list[str]:
    """組出單一測試 binary 的執行參數。"""
    args = [str(b.path)]
    if ignored:
        args += ["--ignored", ignored]
    elif (b.crate, b.kind, b.name) in SHOW_OUTPUT_BINARIES:
        args.append("--show-output")
    return args


def run_binary(b: TestBinary, env: dict[str, str], log_dir: Path, *, timeout: int, ignored: str | None, threads: str) -> BinaryResult:
    suffix = f".ign-{ignored}" if ignored else ""
    log = log_dir / f"{b.crate}.{b.kind or 'bin'}.{b.name}{suffix}.log"
    e = binary_env(env, b, threads=threads)
    args = binary_args(b, ignored=ignored)
    t0 = time.time()
    posix = os.name == "posix"
    with open(log, "wb") as f:
        kw = {"process_group": 0} if posix else {"creationflags": getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)}
        p = subprocess.Popen(args, cwd=b.cwd, env=e, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT, **kw)
        try:
            rc: int | str = p.wait(timeout)
        except subprocess.TimeoutExpired:
            stop_process_tree(p)
            rc = "TIMEOUT"
        except BaseException:
            stop_process_tree(p)
            raise
    passed, failed = _summ(log)
    return BinaryResult(b.name, rc, time.time() - t0, passed, failed, log, "ignored" if ignored else "tests", b.crate)


def stop_process_tree(p) -> None:
    """只終止本次啟動的行程群，並等父行程回收後才繼續。"""
    if os.name == "posix":
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    else:
        killed = subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True, timeout=30)
        if killed.returncode != 0 and p.poll() is None:
            raise RuntimeError(f"無法終止本次行程樹 pid={p.pid}")
    p.wait()


def build_with_timeout(cmd, *, cwd, env, stdout, stderr, timeout) -> int:
    kw = {"process_group": 0} if os.name == "posix" else {"creationflags": getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)}
    p = subprocess.Popen(cmd, cwd=cwd, env=env, stdout=stdout, stderr=stderr, **kw)
    try:
        return p.wait(timeout=timeout)
    except BaseException:
        stop_process_tree(p)
        raise


# ---------------------------------------------------------------------------------------
# 自檢
# ---------------------------------------------------------------------------------------
def selfcheck(workdir: Path, platform: str = "linux", *, deadline: float | None = None) -> tuple[bool, str]:
    """編譯並執行會 abort 子行程的小程式，確認子行程的計數留在計數檔內。回傳（通過, 說明）。"""
    prof, cov, _host = llvm_tools(deadline=deadline)
    workdir = Path(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    src = workdir / "selfcheck.rs"
    src.write_text(SELFCHECK_RS, encoding="utf-8")
    exe = workdir / ("selfcheck.exe" if platform == "windows" else "selfcheck")
    cmd = ["rustc", *rustflags(platform).split(), str(src), "-o", str(exe)]
    def remaining():
        return max(0.001, deadline - time.monotonic()) if deadline is not None else 120

    r = subprocess.run(cmd, capture_output=True, text=True, timeout=remaining())
    if r.returncode != 0:
        return False, f"自檢程式編譯失敗：{r.stderr.strip()[:300]}"
    pool = workdir / "pool"
    shutil.rmtree(pool, ignore_errors=True)
    pool.mkdir()
    env = dict(os.environ, **profile_env(pool, platform))
    subprocess.run([str(exe)], env=env, capture_output=True, text=True, timeout=remaining())
    files = [p for p in pool.glob("*.profraw") if p.stat().st_size > 0]
    if not files:
        return False, "自檢沒有產生任何計數檔"
    lst = workdir / "files.txt"
    lst.write_text("\n".join(str(p) for p in files), encoding="utf-8")
    m = subprocess.run(merge_command(prof, lst, workdir / "m.profdata"), capture_output=True, text=True, timeout=remaining())
    if m.returncode != 0:
        return False, f"自檢合併失敗：{m.stderr.strip()[:300]}"
    ex = subprocess.run(
        [str(cov), "export", "-format=lcov", f"-instr-profile={workdir / 'm.profdata'}", str(exe)], capture_output=True, text=True, timeout=remaining()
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
# 工作區五個 crate 維持 opt-level=0（opt-level=1 在 Linux 實證造成 llvm-cov 6307 個函式計數不符與 90 行已覆蓋產品碼
# 遺失計數），外部相依則改為不插樁並以 opt-level=3 編譯；對窮舉類 lib binary 維持較高單檔逾時：
# - sw_proto／sw_core：Windows MSVC 工作區插樁實測分別約 1482 秒與 1493 秒（run 51724412772），給 2400 秒。
# - v053_convergence：run 51724412772 實測 121.5 秒，已移出加長逾時清單並回到預設 900 秒。
SLOW_LIB_TIMEOUTS: dict[tuple[str, str, str], int] = {
    ("sw-proto", "lib", "sw_proto"): 2400,
    ("sw-core", "lib", "sw_core"): 2400,
}
# 實測資料隨版本保存；逾時值是保守下限，不能當成成功或零成本。
WINDOWS_DURATIONS = json.loads((Path(__file__).parent / "data" / "windows-durations.json").read_text(encoding="utf-8"))
SHARD_WEIGHTS: dict[tuple[str, str, str], int] = {
    tuple(ident.split("::")): max(1, math.ceil(row["seconds"]))
    for ident, row in WINDOWS_DURATIONS["binaries"].items()
}


def binary_timeout(b: TestBinary, default_timeout: int) -> int:
    """回傳該測試 binary 的逾時秒數；僅指定的窮舉 binary 調高下限，其餘維持預設值。"""
    override = SLOW_LIB_TIMEOUTS.get((b.crate, b.kind, b.name))
    return max(default_timeout, override) if override is not None else default_timeout


def binary_id(b: TestBinary) -> str:
    """單一測試 binary 的穩定識別字串，用於分批完整度核對。"""
    return f"{b.crate}::{b.kind or 'bin'}::{b.name}"


def parse_shard(spec: str) -> tuple[int, int]:
    """解析 `I/N`（1 起算、1 <= I <= N）。"""
    parts = spec.strip().split("/")
    if len(parts) != 2 or not all(p.isdigit() for p in parts):
        raise ValueError(f"--shard 格式不合法（須為 I/N）：{spec!r}")
    index, total = int(parts[0]), int(parts[1])
    if total < 1 or not (1 <= index <= total):
        raise ValueError(f"--shard 範圍不合法（須滿足 1 <= I <= N）：{spec!r}")
    return index, total


def select_shard_binaries(binaries: list[TestBinary], index: int, total: int) -> list[TestBinary]:
    """依權重與字典序做決定性平衡分批，確保所有 shard 聯集恰好涵蓋每個 binary 一次。"""
    if total == 1:
        return sorted(binaries, key=lambda b: (b.crate, b.kind, b.name))
    ordered = sorted(
        binaries,
        key=lambda b: (-SHARD_WEIGHTS.get((b.crate, b.kind, b.name), 5), b.crate, b.kind, b.name),
    )
    loads = [0] * total
    buckets: list[list[TestBinary]] = [[] for _ in range(total)]
    for b in ordered:
        target = min(range(total), key=lambda k: (loads[k], k))
        buckets[target].append(b)
        loads[target] += SHARD_WEIGHTS.get((b.crate, b.kind, b.name), 5)
    return buckets[index - 1]


def add_run_arguments(p) -> None:
    p.add_argument("--root", default=".")
    p.add_argument("--out", required=True, help="輸出目錄（lcov.info、meta.json、run.tsv、logs/）；必須不存在或為空")
    p.add_argument("--platform", choices=["linux", "windows"], default="linux" if os.name == "posix" else "windows")
    p.add_argument("--package", action="append", dest="packages", help="只建置與量測這些 package（預設整個 workspace）")
    p.add_argument("--crate", action="append", dest="crates", help="納入 lcov 的 crate（預設 K1 的五個）")
    p.add_argument("--skip-tests-of", action="append", default=None, metavar="CRATE", help="照常建置但不執行這個 crate 自己的測試（記在 meta 的 skipped_test_crates；可重複）")
    p.add_argument("--ignored-prefix", action="append", default=None, help="另以 `--ignored <前綴>` 再跑一輪（預設 Linux 為 cap_posix_pty__；給空字串關閉）")
    p.add_argument("--threads", default="4", help="RUST_TEST_THREADS（一般輪；ignored 輪固定為 1）。預設 4＝GitHub 託管 runner 的核心數；依賴實時處理速度的測試插樁後仍可能紅燈（目前清單見 docs/rust-coverage-v053.md）")
    p.add_argument("--bin-timeout", type=int, default=DEFAULT_BIN_TIMEOUT, help="單一 binary 逾時秒數（sw-proto／sw-core lib 下限 2400 秒）")
    p.add_argument("--shard", default=None, help="分批執行，格式 I/N（1 起算）；省略則執行全部測試 binary")
    p.add_argument("--max-seconds", type=float, default=4200, help="整次量測預算秒數（含建置）；耗盡時保存部分紀錄並失敗退出")
    p.add_argument("--deadline-epoch", type=float, help="job 開始即設定的絕對截止秒數；扣除前置耗時並保留上傳時間")
    p.add_argument("--no-isolate", action="store_true", help="不建立拋棄式 HOME／XDG 與替身（不建議）")
    p.add_argument("--skip-selfcheck", action="store_true", help="略過子行程計數自檢（僅開發用；run_ok 為假，judge／gate 拒收）")
    p.add_argument("--allow-dirty", action="store_true", help="允許工作樹不乾淨（結果在 meta 標記 dirty，judge 預設不接受）")


def _git(root: Path, *a: str) -> str:
    return subprocess.run(["git", "-C", str(root), *a], capture_output=True, text=True, check=True).stdout


def _sources(root: Path, crates: tuple[str, ...]) -> dict[str, str]:
    out: dict[str, str] = {}
    for c in crates:
        for p in sorted((root / "crates" / c / "src").rglob("*.rs")):
            out[p.relative_to(root).as_posix()] = source_sha256(p.read_bytes())
    return out


def cmd_run(args) -> int:
    # 名稱刻意短：測試會在 TMPDIR 底下建 Unix socket，路徑長度有上限（約 108 bytes）
    private_tmp = Path(tempfile.mkdtemp(prefix="swcov-"))
    try:
        return _run(args, private_tmp)
    except subprocess.TimeoutExpired:
        out = Path(args.out).resolve()
        meta = json.loads((out / "meta.json").read_text(encoding="utf-8"))
        meta["run_ok"] = False
        meta["budget_exhausted"] = True
        meta["problems"].append("量測預算耗盡，已保存完成部分")
        _write_meta(out, meta)
        return 4
    finally:
        shutil.rmtree(private_tmp, ignore_errors=True)


def _run(args, private_tmp: Path) -> int:  # noqa: C901 - 流程式腳本，逐步印出進度
    root = Path(args.root).resolve()
    out = Path(args.out).resolve()
    platform = args.platform
    crates = tuple(args.crates) if args.crates else DEFAULT_CRATES
    if not math.isfinite(args.max_seconds) or args.max_seconds <= 0:
        print("--max-seconds 必須為有限正數", file=sys.stderr)
        return 2
    budget = args.max_seconds
    job_deadline = getattr(args, "deadline_epoch", None)
    if job_deadline is not None:
        if not math.isfinite(job_deadline):
            print("--deadline-epoch 必須為有限數", file=sys.stderr)
            return 2
        budget = min(budget, job_deadline - time.time())
    deadline = time.monotonic() + max(0, budget)

    def remaining() -> float:
        left = deadline - time.monotonic()
        if left <= 0:
            raise subprocess.TimeoutExpired("coverage budget", args.max_seconds)
        return left
    try:
        shard = parse_shard(args.shard) if getattr(args, "shard", None) is not None else None
    except ValueError as exc:
        print(str(exc), file=sys.stderr)
        return 2
    if out.exists() and any(out.iterdir()):
        print(f"輸出目錄 {out} 非空；請換一個新目錄（避免舊計數混入）", file=sys.stderr)
        return 2
    out.mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(exist_ok=True)
    pool = out / "profraw"
    pool.mkdir()
    (out / "run.tsv").touch()
    _write_meta(out, {"schema": 1, "platform": platform, "run_ok": False, "problems": ["量測尚未完成"], "failed_binaries": []})
    remaining()
    prof, cov, host = llvm_tools(deadline=deadline)
    commit = _git(root, "rev-parse", "HEAD").strip()
    dirty = bool(_git(root, "status", "--porcelain").strip())
    if dirty and not args.allow_dirty:
        print("工作樹不乾淨：量測結果會被 judge 拒收；先提交，或加 --allow-dirty 僅作開發用途", file=sys.stderr)
        return 2
    toolchain = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, timeout=remaining()).stdout.splitlines()[0]
    meta: dict = {
        "schema": 1,
        "platform": platform,
        "commit": commit,
        "dirty": dirty,
        "target": host,
        "toolchain": toolchain,
        "rustflags": rustflags(platform),
        "instrumentation_scope": "workspace_only",
        "external_deps_opt_level": EXTERNAL_DEPS_OPT_LEVEL,
        "run_ok": False,
        "failed_binaries": [],
        "sources": {},
        "coverage_map": {},
        "selfcheck": {"ok": False, "message": "未執行（--skip-selfcheck）"},
        "problems": [],
    }
    t_start = time.time()
    meta["max_seconds"] = args.max_seconds
    meta["deadline_epoch"] = job_deadline
    meta["effective_budget_seconds"] = max(0, budget)
    _write_meta(out, meta)
    if not args.skip_selfcheck:
        ok, msg = selfcheck(out / "selfcheck", platform, deadline=deadline)
        meta["selfcheck"] = {"ok": ok, "message": msg}
        print(("自檢通過：" if ok else "自檢失敗：") + msg, flush=True)
        if not ok:
            meta["problems"].append(f"自檢失敗：{msg}")
            # Linux 直接停；Windows 仍跑完建置與測試（讓 CI 看得到工具鏈能不能跑），但最後 run_ok 為假
            if platform == "linux":
                _write_meta(out, meta)
                return 4
    # ---- 建置 ----
    # 工作區 crate 經 RUSTC_WORKSPACE_WRAPPER 以 opt-level=0 插樁；外部相依不插樁且以 opt-level=3 編譯。
    try:
        wrapper_exe = build_workspace_wrapper(out / "wrapper", platform, timeout=remaining())
    except RuntimeError as exc:
        meta["problems"].append(str(exc))
        _write_meta(out, meta)
        print(meta["problems"][-1], file=sys.stderr)
        return 4
    env, cmd = build_invocation(wrapper_exe, args.packages)
    print("建置：" + " ".join(cmd), flush=True)
    t0 = time.time()
    with open(out / "cargo-build.jsonl", "wb") as jf, open(out / "logs" / "build.log", "wb") as ef:
        rc = build_with_timeout(cmd, cwd=root, env=env, stdout=jf, stderr=ef, timeout=remaining())
    meta["build_seconds"] = round(time.time() - t0, 1)
    if rc != 0:
        meta["problems"].append(f"cargo 建置失敗（rc={rc}），見 logs/build.log")
        _write_meta(out, meta)
        print(meta["problems"][-1], file=sys.stderr)
        return 4
    plan = plan_binaries((out / "cargo-build.jsonl").read_text(encoding="utf-8", errors="replace").splitlines())
    # 只略過執行、不改建置範圍：少建置幾個 package 會改變相依的 feature 組合，量到的就不是同一份程式。
    skipped = sorted(set(getattr(args, "skip_tests_of", None) or []))
    unknown = [c for c in skipped if c not in {b.crate for b in plan.tests}]
    if unknown:
        meta["problems"].append(f"--skip-tests-of 指定了沒有測試的 crate：{unknown}")
        _write_meta(out, meta)
        print(meta["problems"][-1], file=sys.stderr)
        return 4
    meta["skipped_test_crates"] = skipped
    runnable = [b for b in plan.tests if b.crate not in skipped]
    all_test_ids = sorted(binary_id(b) for b in runnable)
    selected_tests = select_shard_binaries(runnable, shard[0], shard[1]) if shard else runnable
    if shard is not None:
        meta["shard"] = {
            "index": shard[0],
            "total": shard[1],
            "binaries": sorted(binary_id(b) for b in selected_tests),
            "all_binaries": all_test_ids,
        }
        print(
            f"建置完成（{meta['build_seconds']} 秒）：共 {len(runnable)} 個測試 binary、{len(plan.bins)} 個執行檔；"
            f"本批 shard {shard[0]}/{shard[1]} 執行 {len(selected_tests)} 個",
            flush=True,
        )
    else:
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
        timeout = min(remaining(), args.bin_timeout if ignored else binary_timeout(b, args.bin_timeout))
        r = run_binary(b, run_env, logs, timeout=timeout, ignored=ignored, threads=threads)
        tag = f"{b.crate}::{b.name}" + (f"[--ignored {ignored}]" if ignored else "")
        print(f"  {'OK ' if r.returncode == 0 else 'FAIL'} {tag} rc={r.returncode} {r.seconds:.1f}s passed={r.passed} failed={r.failed}", flush=True)
        return r

    t0 = time.time()
    pending = [(b, pre) for pre in [None, *prefixes] for b in selected_tests]
    meta["unrun_binaries"] = [binary_id(b) for b, _ in pending]
    _write_meta(out, meta)
    failed: list[BinaryResult] = []
    for index, (b, pre) in enumerate(pending):
        if time.monotonic() >= deadline:
            meta["budget_exhausted"] = True
            meta["problems"].append("量測預算耗盡，停止派發測試")
            break
        r = do(b, pre)
        results.append(r)
        if r.returncode != 0:
            failed.append(r)
        # 每支程式結束即落盤；取消或下一支啟動失敗仍保留先前結果。
        with open(out / "run.tsv", "a", encoding="utf-8") as f:
            f.write(f"{r.crate}\t{r.name}\t{r.phase}\t{r.returncode}\t{r.seconds:.1f}\t{r.passed}\t{r.failed}\t{r.log.name}\n")
            f.flush()
            os.fsync(f.fileno())
        meta["failed_binaries"] = [f"{r.crate}::{r.name}[{r.phase}] rc={r.returncode}" for r in failed]
        meta["unrun_binaries"] = [binary_id(b) for b, _ in pending[index + 1:]]
        _write_meta(out, meta)
    meta["run_seconds"] = round(time.time() - t0, 1)
    meta["failed_binaries"] = [f"{r.crate}::{r.name}[{r.phase}] rc={r.returncode}" for r in failed]
    _write_meta(out, meta)
    remaining()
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
        m = subprocess.run(merge_command(prof, lst, out / "merged.profdata"), capture_output=True, text=True, timeout=remaining())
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
        e = subprocess.run(export_command(cov, out / "merged.profdata", rsp), capture_output=True, text=True, timeout=remaining())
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
    pending = out / "meta.json.tmp"
    with pending.open("w", encoding="utf-8") as f:
        f.write(json.dumps(meta, ensure_ascii=False, indent=1, sort_keys=True) + "\n")
        f.flush()
        os.fsync(f.fileno())
    pending.replace(out / "meta.json")


# ---------------------------------------------------------------------------------------
# merge-shards：合併同一平台多批 shard 的 lcov 與 manifest，並嚴格核對涵蓋完整
# ---------------------------------------------------------------------------------------
def add_merge_shards_arguments(p) -> None:
    p.add_argument("--out", required=True, help="合併後輸出目錄（必須不存在或為空）")
    p.add_argument("--input", action="append", default=[], help="單一 shard 的輸出目錄（可重複）")
    p.add_argument("--expected-shards", type=int, default=None, help="預期的 shard 總數（若指定則必須恰好收齊 1..N）")
    p.add_argument("--platform", choices=["linux", "windows"], default="windows", help="無有效 shard 時寫入失敗 manifest 的平台名")
    p.add_argument("--crate", action="append", dest="crates", help="納入 lcov 的 crate（預設 K1 的五個）")


def merge_shards(
    inputs: list[Path],
    out: Path,
    *,
    expected_shards: int | None = None,
    platform_hint: str = "windows",
    crates: tuple[str, ...] = DEFAULT_CRATES,
) -> tuple[bool, dict]:
    """合併同一平台各 shard 的量測產物；任何缺批、重複、失敗、不符或涵蓋缺口皆使 run_ok 為假。"""
    out = Path(out).resolve()
    if out.exists() and any(out.iterdir()):
        raise ValueError(f"輸出目錄 {out} 非空；請換一個新目錄")
    out.mkdir(parents=True, exist_ok=True)
    problems: list[str] = []
    failed_binaries: list[str] = []
    loaded: list[tuple[Path, dict]] = []
    for raw in inputs:
        d = Path(raw)
        meta_p = d / "meta.json"
        if not d.is_dir() or not meta_p.is_file():
            problems.append(f"shard 目錄 {d} 缺少 meta.json（該批未完成）")
            continue
        try:
            m = json.loads(meta_p.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            problems.append(f"shard {d} 的 meta.json 無法解析：{exc}")
            continue
        if not isinstance(m, dict) or m.get("schema") != 1:
            problems.append(f"shard {d} 的 meta.json schema 不合法")
            continue
        loaded.append((d, m))

    if not loaded:
        problems.append("沒有任何可用的 shard 輸出")
        meta = {
            "schema": 1,
            "platform": platform_hint,
            "commit": "",
            "dirty": False,
            "run_ok": False,
            "failed_binaries": [],
            "sources": {},
            "coverage_map": {},
            "selfcheck": {"ok": False, "message": "無任何完成之 shard"},
            "problems": problems,
        }
        _write_meta(out, meta)
        return False, meta

    ref_dir, ref = loaded[0]
    platform = str(ref.get("platform") or platform_hint)
    commit = str(ref.get("commit") or "")
    dirty = any(bool(m.get("dirty")) for _, m in loaded)
    target = str(ref.get("target") or "")
    toolchain = str(ref.get("toolchain") or "")
    flags = str(ref.get("rustflags") or "")
    ref_sources = ref.get("sources") if isinstance(ref.get("sources"), dict) else {}
    ref_cov_map = ref.get("coverage_map") if isinstance(ref.get("coverage_map"), dict) else {}

    seen_indices: dict[int, Path] = {}
    totals: set[int] = set()
    ref_all_bins: list[str] | None = None
    seen_bins: dict[str, int] = {}
    merged_lcov: dict[str, dict[int, int]] = {}
    stray_total = 0
    good_total = 0
    empty_total = 0
    selfcheck_all_ok = True
    run_tsv_lines: list[str] = []
    stray_re = re.compile(rf"(\d+) {STRAY_PROBLEM_MARK}")

    for d, m in loaded:
        sh = m.get("shard")
        idx: int | None = None
        if not isinstance(sh, dict) or not isinstance(sh.get("index"), int) or not isinstance(sh.get("total"), int):
            problems.append(f"shard {d} 缺少合法的 shard 欄位")
        else:
            idx, tot = sh["index"], sh["total"]
            totals.add(tot)
            if idx < 1 or idx > tot:
                problems.append(f"shard {d} 的 index/total 越界：{idx}/{tot}")
            elif idx in seen_indices:
                problems.append(f"shard {idx}/{tot} 重複提供（{seen_indices[idx]} 與 {d}）")
            else:
                seen_indices[idx] = d
            bins = sh.get("binaries")
            all_bins = sh.get("all_binaries")
            if not isinstance(bins, list) or not isinstance(all_bins, list):
                problems.append(f"shard {d} 缺少 binaries／all_binaries 清單")
            else:
                if ref_all_bins is None:
                    ref_all_bins = list(all_bins)
                elif list(all_bins) != ref_all_bins:
                    problems.append(f"shard {d} 的 all_binaries 清單與其他批不同")
                for b_id in bins:
                    if b_id in seen_bins:
                        problems.append(f"測試 binary {b_id} 在 shard {seen_bins[b_id]} 與 shard {idx} 重複執行")
                    else:
                        seen_bins[b_id] = idx

        tag = f"shard-{idx}" if idx is not None else d.name
        if m.get("platform") != platform:
            problems.append(f"{tag} platform 不一致：{m.get('platform')!r} != {platform!r}")
        if m.get("commit") != commit:
            problems.append(f"{tag} commit 不一致：{m.get('commit')!r} != {commit!r}")
        if str(m.get("target") or "") != target:
            problems.append(f"{tag} target 不一致：{m.get('target')!r} != {target!r}")
        if str(m.get("toolchain") or "") != toolchain:
            problems.append(f"{tag} toolchain 不一致：{m.get('toolchain')!r} != {toolchain!r}")
        if str(m.get("rustflags") or "") != flags:
            problems.append(f"{tag} rustflags 不一致：{m.get('rustflags')!r} != {flags!r}")
        if m.get("sources") != ref_sources:
            problems.append(f"{tag} sources 雜湊與 {ref_dir.name} 不一致")
        if m.get("coverage_map") != ref_cov_map:
            problems.append(f"{tag} coverage_map 與 {ref_dir.name} 不一致")
        sc = m.get("selfcheck")
        if not (isinstance(sc, dict) and sc.get("ok") is True):
            selfcheck_all_ok = False
            problems.append(f"{tag} 自檢未通過")
        for fb in m.get("failed_binaries") or []:
            failed_binaries.append(f"[{tag}] {fb}")
        if not m.get("run_ok"):
            problems.append(f"{tag} run_ok 為假")
        for p_msg in m.get("problems") or []:
            sm = stray_re.match(str(p_msg))
            if sm:
                stray_total += int(sm.group(1))
            else:
                problems.append(f"{tag}：{p_msg}")
        pr = m.get("profraw")
        if isinstance(pr, dict):
            good_total += int(pr.get("good", 0))
            empty_total += int(pr.get("empty", 0))
            if int(pr.get("empty", 0)) > 0:
                problems.append(f"{tag} 有 {pr.get('empty')} 個空的計數檔")
        tsv = d / "run.tsv"
        if tsv.is_file():
            run_tsv_lines.extend(tsv.read_text(encoding="utf-8", errors="replace").splitlines())

        lcov_p = d / "lcov.info"
        if not lcov_p.is_file():
            problems.append(f"{tag} 缺少 lcov.info")
            continue
        data, stats = parse_lcov(lcov_p.read_text(encoding="utf-8", errors="replace"), crates)
        if stats["bad_lines"]:
            problems.append(f"{tag} lcov.info 損壞：{stats['bad_lines']} 列無法解析")
            continue
        shard_map = {rel: len(lines) for rel, lines in data.items()}
        if shard_map != ref_cov_map:
            problems.append(f"{tag} lcov.info 與 coverage_map 不符")
            continue
        for rel, lines in data.items():
            dst = merged_lcov.setdefault(rel, {})
            for ln, count in lines.items():
                dst[ln] = dst.get(ln, 0) + count

    if len(totals) > 1:
        problems.append(f"各批宣告的 shard 總數不一致：{sorted(totals)}")
    total_shards = expected_shards if expected_shards is not None else (next(iter(totals)) if len(totals) == 1 else 0)
    if expected_shards is not None and totals and totals != {expected_shards}:
        problems.append(f"預期 {expected_shards} 批，但 shard 宣告為 {sorted(totals)}")
    if total_shards > 0:
        missing_idx = sorted(set(range(1, total_shards + 1)) - set(seen_indices))
        if missing_idx:
            problems.append(f"缺少 shard：{missing_idx}（預期 1..{total_shards}）")
    if ref_all_bins is not None:
        missing_bins = sorted(set(ref_all_bins) - set(seen_bins))
        extra_bins = sorted(set(seen_bins) - set(ref_all_bins))
        if missing_bins:
            problems.append(f"漏跑 {len(missing_bins)} 個測試 binary：{', '.join(missing_bins[:10])}")
        if extra_bins:
            problems.append(f"出現未規劃的測試 binary：{', '.join(extra_bins[:10])}")

    run_ok = bool(not problems and not failed_binaries and selfcheck_all_ok and merged_lcov and empty_total == 0 and good_total > 0)
    out_problems = list(problems)
    if stray_total > 0:
        out_problems.append(f"{stray_total} {STRAY_PROBLEM_MARK}（由 {total_shards} 批彙整，皆已併入合併）")

    if run_ok:
        with open(out / "lcov.info", "w", encoding="utf-8") as f:
            for rel in sorted(merged_lcov):
                f.write(f"SF:{rel}\n")
                for ln, c in sorted(merged_lcov[rel].items()):
                    f.write(f"DA:{ln},{c}\n")
                f.write("end_of_record\n")
    if run_tsv_lines:
        (out / "run.tsv").write_text("\n".join(run_tsv_lines) + "\n", encoding="utf-8")

    meta = {
        "schema": 1,
        "platform": platform,
        "commit": commit,
        "dirty": dirty,
        "target": target,
        "toolchain": toolchain,
        "rustflags": flags,
        "run_ok": run_ok,
        "failed_binaries": failed_binaries,
        "sources": ref_sources,
        "coverage_map": ref_cov_map if run_ok else {},
        "selfcheck": {
            "ok": selfcheck_all_ok,
            "message": f"全部 {total_shards} 批子行程計數自檢通過" if selfcheck_all_ok else "至少有一批自檢失敗",
        },
        "problems": out_problems,
        "profraw": {"good": good_total, "empty": empty_total, "stray": stray_total},
        "lcov": {
            "files": len(merged_lcov),
            "lines": sum(len(v) for v in merged_lcov.values()),
            "bad_lines": 0,
        }
        if run_ok
        else {"files": 0, "lines": 0, "bad_lines": 0},
        "shards": {"total": total_shards, "present": sorted(seen_indices), "binaries": len(seen_bins)},
    }
    _write_meta(out, meta)
    return run_ok, meta


def cmd_merge_shards(args) -> int:
    crates = tuple(args.crates) if args.crates else DEFAULT_CRATES
    ok, meta = merge_shards(
        [Path(x) for x in args.input],
        Path(args.out),
        expected_shards=args.expected_shards,
        platform_hint=args.platform,
        crates=crates,
    )
    print(f"合併分批完成：platform={meta['platform']} run_ok={ok} shards={meta.get('shards')} 輸出 {args.out}")
    for fb in meta.get("failed_binaries") or []:
        print(f"  失敗：{fb}")
    for p in meta.get("problems") or []:
        print(f"  問題：{p}")
    return 0 if ok else 4
