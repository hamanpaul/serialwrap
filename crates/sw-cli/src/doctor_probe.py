# 同一個直譯器執行兩項既有探測；完成一項即回傳快照，父行程維持原來的五秒期限。
import _thread
import json
import os
import sys

original_stdout = sys.stdout
buffers = {}

class Capture:
    def write(self, text):
        buffers[_thread.get_ident()].append(text)
        return len(text)

    def flush(self):
        pass

    def __getattr__(self, name):
        return getattr(original_stdout, name)

sys.stdout = Capture()

results = [None, None]
result_lock = _thread.allocate_lock()

def probe(index, code, done):
    output = []
    buffers[_thread.get_ident()] = output
    rc = 0
    try:
        exec(code, {})
    except BaseException as error:
        if isinstance(error, SystemExit):
            rc = error.code
            rc = 0 if rc is None else int(rc) if isinstance(rc, int) else 1
            # CPython 先轉 C long，溢位視為 -1，再依原平台的退出碼處理。
            limit = 0x7fffffff if os.name == 'nt' else sys.maxsize
            if not -limit - 1 <= rc <= limit:
                rc = -1
            # POSIX 取低八位；Windows PAL 使用 signed i32。
            rc &= 0xffffffff if os.name == 'nt' else 0xff
            if rc >= 0x80000000:
                rc -= 0x100000000
        elif isinstance(error, KeyboardInterrupt):
            if os.name == 'nt':
                rc = -1073741510
            else:
                # 用內建的 _signal：標準庫的 signal 載不進來時也要能發布結果。
                import _signal
                # CPython 重送 SIGINT；繼承的遮罩封鎖它時，改以 128 + SIGINT 退出。
                blocked = _signal.pthread_sigmask(_signal.SIG_BLOCK, [])
                rc = 130 if _signal.SIGINT in blocked else -2
        else:
            rc = 1
    with result_lock:
        results[index] = [rc, ''.join(output), '']
        print(json.dumps(results), file=original_stdout, flush=True)
    done.release()

pending = []
for index, code in enumerate(["import sys;print('%d.%d.%d'%sys.version_info[:3])",
                              "import yaml;print(getattr(yaml,'__version__','已安裝'))"]):
    done = _thread.allocate_lock()
    done.acquire()
    pending.append(done)
    _thread.start_new_thread(probe, (index, code, done))
for done in pending:
    done.acquire()
os._exit(0)
