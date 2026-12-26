"""本輪 idle_s0／idle_s1 的量測附件：只附加逐執行緒與停止數據，量測與判定均呼叫原版 bench_v053。"""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from scripts.rust.bench_v053 import cli, runner, rig, scenarios

if '_worker' in sys.argv:
    original_snap = rig.snap
    original_delta = rig.delta
    thread_rows = []
    stop_rows = []
    original_stop = rig.DaemonProc.stop

    def stop(daemon):
        import time
        started = time.monotonic()
        try:
            return original_stop(daemon)
        finally:
            stop_rows.append(dict(elapsed_ms=(time.monotonic()-started)*1000,
                                  returncode=daemon.p.returncode if daemon.p else None))

    rig.DaemonProc.stop = stop

    def snap(pid):
        result = original_snap(pid)
        for tid, entry in result['th'].items():
            try:
                entry['name'] = Path(f'/proc/{pid}/task/{tid}/comm').read_text().strip()
            except OSError:
                entry['name'] = 'unknown'
        return result

    def delta(a, b):
        result = original_delta(a, b)
        for tid in sorted(b['th']):
            y = b['th'][tid]
            x = a['th'].get(tid, dict(run_ns=0, vol=0))
            thread_rows.append(dict(tid=tid, name=y['name'], seconds=result['secs'],
                                    cpu_ms=(y['run_ns']-x['run_ns'])/1e6,
                                    wakes=y['vol']-x['vol'],
                                    lifetime='both' if tid in a['th'] else 'new'))
        for tid in sorted(a['th'].keys() - b['th'].keys()):
            thread_rows.append(dict(tid=tid, name=a['th'][tid]['name'], seconds=result['secs'],
                                    cpu_ms=None, wakes=None, lifetime='gone'))
        return result

    rig.snap = snap
    rig.delta = delta
    for name in ('idle_s0', 'idle_s1'):
        original = scenarios.SCENARIOS[name]
        def measured(ctx, fn=original):
            result = fn(ctx)
            ctx.extras['per_thread'] = thread_rows
            ctx.extras['owned_daemon_stop'] = stop_rows
            return result
        scenarios.SCENARIOS[name] = measured
else:
    original_popen = runner.subprocess.Popen
    def popen(argv, *args, **kwargs):
        if isinstance(argv, list) and argv[1:5] == ['-u', '-m', 'scripts.rust.bench_v053', '_worker']:
            argv = [argv[0], '-u', str(Path(__file__).resolve()), *argv[4:]]
        return original_popen(argv, *args, **kwargs)
    runner.subprocess.Popen = popen
    # 原版 schedule 不保留 extras；在不改動樣本或 judge 的情況下另存逐輪附件。
    original_call = runner.WorkerRunner.__call__
    def call(self, side, variant, scenario, round_idx, warmup):
        result = original_call(self, side, variant, scenario, round_idx, warmup)
        import json
        with (ROOT / 'target/v053-idle/per-thread.jsonl').open('a') as out:
            out.write(json.dumps(dict(side=side, variant=variant, scenario=scenario,
                                      round=round_idx, warmup=warmup, extras=result.extras,
                                      errors=result.errors), ensure_ascii=False)+'\n')
        print(f'{scenario} {round_idx} {side} 結束，errors={result.errors}', flush=True)
        return result
    runner.WorkerRunner.__call__ = call

raise SystemExit(cli.main(sys.argv[1:]))
