"""僅對自己建立的隔離 daemon 取樣；配置追蹤與未插樁 RSS 分開。"""
import json, os, re, signal, sys, time, uuid
from pathlib import Path
from scripts.rust.bench_v053 import isolation, rig

def wait_dump(path, *, timeout=30):
    """只接受本次專屬成品；逾時必須讓樣本失敗。"""
    deadline = time.monotonic() + timeout
    while not path.is_file():
        if time.monotonic() >= deadline:
            raise TimeoutError(f"heap dump 未完整發布：{path}")
        time.sleep(0.01)


def main():
    out = Path(os.environ['EVIDENCE'])
    for n in (0, 1, 4, 8):
        for traced in (False, True):
            root = Path(os.environ['TMPDIR']) / f'profile-{n}-{traced}'
            env = isolation.make_sandbox(root)
            prefix = out / f'profile-{n}-{traced}'
            dump_path = Path(str(prefix) + f'.{uuid.uuid4().hex}.heap')
            if traced:
                env.update(LD_PRELOAD=os.environ['SW_HEAP_PROBE'], SW_HEAP_DUMP=str(dump_path))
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
                    wait_dump(dump_path)
                    dump_path.replace(Path(str(prefix) + '.heap'))
                print(n, traced, rig.rollup(d.pid),flush=True)
            finally:
                d.stop(); boards.close()


if __name__ == "__main__":
    main()
