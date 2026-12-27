"""worker 的啟動、逾時與回收（POSIX）。

每次量測都是一個獨立的 worker 子行程（新的 session／行程群組），在自己的 /tmp/sw.* 沙箱裡起拋棄式
daemon。閒置與掃描類的「空 PID namespace 對照組」以 unshare 包住整個 worker；做不到就不產生資料
（該列判證據不足），不退而求其次。結束後依 /proc/<pid>/exe 與沙箱路徑掃殘留行程，有就整次結果作廢。
"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

from . import identity, isolation, rig, schedule
from .schedule import RunResult

REPO_ROOT = Path(__file__).resolve().parents[3]
NS_FLAGS = ["--user", "--map-root-user", "--pid", "--fork", "--mount-proc", "--mount", "--net", "--ipc"]
NS_SCRIPT = ('set -e; mount -t devpts -o newinstance,ptmxmode=0666,mode=0620 devpts /dev/pts; '
             'if [ ! -L /dev/ptmx ]; then mount --bind /dev/pts/ptmx /dev/ptmx; fi; '
             'mount -t tmpfs tmpfs /run; '
             'mkdir -p /run/user /run/systemd/system; '
             'exec "$@"')
_PIDNS_OK: bool | None = None


def pidns_available() -> bool:
    global _PIDNS_OK
    if _PIDNS_OK is None:
        unshare = shutil.which("unshare")
        if not unshare:
            _PIDNS_OK = False
        else:
            try:
                r = subprocess.run([unshare, *NS_FLAGS, "sh", "-c", NS_SCRIPT, "sh", "true"], capture_output=True, timeout=15)
                _PIDNS_OK = r.returncode == 0
            except (OSError, subprocess.SubprocessError):
                _PIDNS_OK = False
    return _PIDNS_OK


def scenario_timeout(scenario: str, params: dict[str, Any]) -> float:
    """每個 scenario 的牆鐘上限（秒）；只是安全網，不作判定。"""
    if scenario.startswith("idle"):
        return params["idle_duration"] + params["idle_warmup"] + 180
    if scenario == "mixed_main":
        return params["mixed_duration"] + 180
    if scenario.startswith("rx_"):
        return params["rx_seconds"] * 2 + params["rx_full_mb"] * 4 + 300
    if scenario.startswith("memory_"):
        return 300 + params["memory_cmds"] * 0.5 + params["capture_n"] * params["capture_mb"] * 3
    if scenario.startswith("rpc_"):
        return 300 + params["status_samples"] * (params["status_interval"] + 2)
    return 600


class WorkerRunner:
    def __init__(self, base_bin: str | Path, cand_bin: str | Path, params: dict[str, Any], bench_root: Path,
                 keep: bool = False, *, worker_module: str = "scripts.rust.bench_v053") -> None:
        # 一律絕對路徑：worker 與 daemon 會改變工作目錄（沙箱），相對路徑在雜湊核對通過後仍會失效
        self.bins = {"base": Path(os.path.abspath(base_bin)), "cand": Path(os.path.abspath(cand_bin))}
        self.params = params
        self.bench_root = Path(bench_root)
        self.keep = keep
        self.worker_module = worker_module
        self.leftovers: list[int] = []
        self._wal_tpl: Path | None = None
        self.exes = [str(self.bins[s] / n) for s in self.bins for n in identity.EXE_NAMES]

    def _wal_template(self) -> Path:
        if self._wal_tpl is None:
            dest = self.bench_root / "wal-template"
            rig.make_wal_template(dest, float(self.params["wal_mib"]))
            self._wal_tpl = dest
        return self._wal_tpl

    def __call__(self, side: str, variant: str, scenario: str, round_idx: int, warmup: bool) -> RunResult:
        if scenario == "mgmt_main" and not self.params.get(f"{side}_bundle"):
            return RunResult(errors=["缺少安裝包，mgmt 不得退回裸執行檔"])
        root = Path(tempfile.mkdtemp(prefix=isolation.SANDBOX_PREFIX, dir=isolation.SANDBOX_PARENT))
        in_ns = variant == "pidns" or scenario == "mgmt_main"
        private_console = scenario in ('idle_console1', 'command_echo', 'mixed_main')
        isolated = in_ns or private_console
        params = dict(self.params, in_namespace=in_ns)
        if scenario == "wal_main":
            params["wal_template"] = str(self._wal_template())
        if isolated and not pidns_available():
            shutil.rmtree(root, ignore_errors=True)
            return RunResult(errors=["無法建立空的 user＋pid＋mount＋net namespace，不以未隔離方式替代"])
        result_path = root / "result.json"
        os.sync()  # 前一次 worker 的寫回（WAL 樣板複製、刪沙箱）不得拖累這次量測；兩側每次都做，所以對稱
        argv = [sys.executable, "-u", "-m", self.worker_module, "_worker", "--scenario", scenario,
                "--bin-dir", str(self.bins[side]), "--root", str(root), "--result", str(result_path), "--side", side,
                "--params", json.dumps(params), "--bench-root", str(self.bench_root)]
        env = isolation.build_env(root)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        if isolated:
            env['SW_BENCH_HOST_DEVPTS'] = str(os.stat('/dev/pts').st_dev)
            # host 對照保留主機 PID 視野，只隔離 mount/user/net/ipc 與 devpts。
            flags = NS_FLAGS if in_ns else [f for f in NS_FLAGS if f not in ('--pid', '--fork', '--mount-proc')]
            argv = [shutil.which("unshare") or "unshare", *flags, "sh", "-c", NS_SCRIPT, "sh", *argv]
        (root / "tmp").mkdir(exist_ok=True)
        log_path = root / "worker.log"
        errors: list[str] = []
        p: subprocess.Popen | None = None
        res = RunResult()
        left: list[int] = []
        try:
            with open(log_path, "wb") as log:
                p = subprocess.Popen(argv, env=env, cwd=REPO_ROOT, stdin=subprocess.DEVNULL, stdout=log,
                                     stderr=subprocess.STDOUT, start_new_session=True)
                try:
                    p.wait(scenario_timeout(scenario, params))
                except subprocess.TimeoutExpired:
                    errors.append(f"worker 逾時（{scenario_timeout(scenario, params):.0f} s），已終止行程群組")
                    rig.kill_group(p.pid)
                    p.wait()
            if p.returncode != 0:
                errors.append(f"worker 異常退出 rc={p.returncode}：" + log_path.read_text(errors="replace")[-600:])
            res = RunResult(errors=errors)
            if result_path.exists():
                data = json.loads(result_path.read_text(encoding="utf-8"))
                res.values = data.get("values") or {}
                res.errors += data.get("errors") or []
                res.load = [float(x) for x in data.get("load") or []]
                res.procs = data.get("procs")
                res.extras = data.get("extras") or {}
            else:
                tail = log_path.read_text(encoding="utf-8", errors="replace")[-600:]
                res.errors.append(f"worker 沒有回報結果（rc={p.returncode}）：{tail}")
            if self.keep:
                res.extras["kept_root"] = str(root)
        finally:
            # 不論正常、逾時或主程序被中斷（KeyboardInterrupt／SystemExit）都要收乾淨：worker 與 daemon 各自成 session，
            # 不會跟著主程序的行程群組一起死。
            if p is not None and p.poll() is None:
                rig.kill_group(p.pid)
                p.wait()
            left = isolation.find_leftovers(root, self.exes, self_pids=[p.pid] if p is not None else [])
            for pid in left:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
            if not self.keep:
                shutil.rmtree(root, ignore_errors=True)
        if left:
            self.leftovers += left
            res.errors.append(f"殘留行程 {left}")
        if res.errors:
            res.values = {}
        return res


def worker_main(args: Any) -> int:
    from .scenarios import SCENARIOS, Ctx

    params = json.loads(args.params)
    root = Path(args.root)
    out: dict[str, Any] = {"values": {}, "errors": [], "load": [], "procs": None, "extras": {}}
    ctx = None
    try:
        env = isolation.make_sandbox(root)
        ctx = Ctx(scenario=args.scenario, side=args.side, bin_dir=Path(args.bin_dir), root=root, env=env, params=params,
                  bench_root=Path(args.bench_root))
        fn = SCENARIOS.get(args.scenario)
        if fn is None:
            raise KeyError(f"未知 scenario {args.scenario}")
        l0 = schedule.read_loadavg()
        try:
            out["values"] = fn(ctx)
        except Exception as e:  # noqa: BLE001
            out["errors"].append(f"{type(e).__name__}: {e}")
        l1 = schedule.read_loadavg()
        out["load"] = [x for x in (l0, l1) if x is not None]
        out["errors"] += ctx.errors
        out["procs"] = (sum(ctx.procs) / len(ctx.procs)) if ctx.procs else float(rig.proc_count())
        out["extras"] = ctx.extras
    except Exception as e:  # noqa: BLE001
        out["errors"].append(f"worker 初始化失敗：{type(e).__name__}: {e}")
    finally:
        if ctx is not None:
            cerr = ctx.cleanup.run()
            if cerr:
                out["extras"]["cleanup_errors"] = cerr
                out["errors"] += [f"cleanup 失敗：{e}" for e in cerr]
        if out["errors"]:
            out["values"] = {}
    Path(args.result).write_text(json.dumps(out, ensure_ascii=False), encoding="utf-8")
    return 0
