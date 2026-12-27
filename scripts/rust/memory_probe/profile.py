"""僅對自己建立的隔離 daemon 取樣；配置追蹤與未插樁 RSS 分開。"""
import json, os, re, signal, sys, time
from pathlib import Path
from scripts.rust.bench_v053 import isolation, rig

out = Path(os.environ['EVIDENCE'])
for n in (0, 1, 4, 8):
    for traced in (False, True):
        root = Path(os.environ['TMPDIR']) / f'profile-{n}-{traced}'
        env = isolation.make_sandbox(root)
        prefix = out / f'profile-{n}-{traced}'
        if traced:
            env.update(LD_PRELOAD=os.environ['SW_HEAP_PROBE'], SW_HEAP_DUMP=str(prefix)+'.heap')
        boards = rig.Boards(n)
        d = rig.DaemonProc(Path(os.environ['PROFILE_BIN']), root, env, n)
        try:
            rig.write_profile(root, [boards.path(i) for i in range(n)])
            d.start()
            if n: d.wait_ready()
            time.sleep(5)
            for name in ('smaps','maps','status'):
                Path(str(prefix)+'.'+name).write_text(Path(f'/proc/{d.pid}/{name}').read_text())
            Path(str(prefix)+'.rollup.json').write_text(json.dumps(rig.rollup(d.pid)))
            if traced:
                os.kill(d.pid, signal.SIGUSR2)
                time.sleep(2)
            print(n, traced, rig.rollup(d.pid),flush=True)
        finally:
            d.stop(); boards.close()
