"""C6：只追蹤自己啟動的 Linux x86_64 測試，以四對標記計算熱段 syscall。"""
import collections, ctypes as c, json, os, platform, signal, sys
if sys.platform != 'linux' or platform.machine() != 'x86_64':
    raise SystemExit('C6 syscall 計數器僅支援 Linux x86_64')
if len(sys.argv) < 2:
    raise SystemExit('用法：c6_trace_syscalls.py 測試執行檔 [測試參數...]')
lib = c.CDLL(None, use_errno=True)
lib.ptrace.restype = c.c_long
# 只追蹤本程式 fork/exec 的測試及其新執行緒，不接受既有 PID。
def ptr(req, pid, addr=0, data=0):
    c.set_errno(0)
    r = lib.ptrace(c.c_uint(req), c.c_uint(pid), c.c_void_p(addr), c.c_void_p(data))
    if r == -1 and c.get_errno():
        raise OSError(c.get_errno(), os.strerror(c.get_errno()))
    return r
class Regs(c.Structure):
    _fields_ = [(n, c.c_ulonglong) for n in 'r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig_rax rip cs eflags rsp ss fs_base gs_base ds es fs gs'.split()]
def read(pid, addr, size):
    result = bytearray()
    for off in range(0, size, 8):
        result += int(ptr(2, pid, addr + off) & ((1 << 64)-1)).to_bytes(8, 'little')
    return bytes(result[:size])
child = os.fork()
if not child:
    ptr(0, 0)
    os.kill(os.getpid(), signal.SIGSTOP)
    os.execvp(sys.argv[1], sys.argv[1:])
os.waitpid(child, 0)
ptr(0x4200, child, 0, 1 | 8 | 16 | 0x100000)
ptr(24, child)
live = {child}
active = None
counts = collections.Counter()
records = []
worker_records = []
workers = collections.defaultdict(collections.Counter)
roles = {}
child_rc = None
mark_error = None
newborn = set()
stderr_partial = {}
names = {0:'read', 1:'write', 3:'close', 5:'fstat', 9:'mmap', 10:'mprotect', 11:'munmap', 12:'brk', 20:'writev', 21:'access', 25:'mremap', 28:'madvise', 39:'getpid', 202:'futex', 262:'newfstatat', 277:'sync_file_range', 332:'statx'}
while live:
    pid, status = os.waitpid(-1, 0x40000000)
    if os.WIFEXITED(status) or os.WIFSIGNALED(status):
        if pid == child:
            child_rc = os.waitstatus_to_exitcode(status)
        live.discard(pid)
        continue
    sig = os.WSTOPSIG(status)
    event = status >> 16
    deliver = 0
    if sig == signal.SIGTRAP | 0x80:
        # GET_SYSCALL_INFO 的 op: 1 entry、2 exit；避免 exec/clone 破壞交替狀態。
        info = c.create_string_buffer(128)
        ptr(0x420e, pid, 128, c.addressof(info))
        if info.raw[0] == 1:
            regs = Regs()
            ptr(12, pid, 0, c.addressof(regs))
            markers = []
            if regs.orig_rax == 1 and regs.rdi == 2:
                data = stderr_partial.get(pid, b'') + read(pid, regs.rsi, regs.rdx)
                lines = data.split(b'\n')
                stderr_partial[pid] = lines.pop()
                for line in lines:
                    if line == b'C6_TRACE_BEGIN': markers.append('begin')
                    elif line == b'C6_TRACE_END': markers.append('end')
            for marker in markers:
                if marker == 'begin':
                    if active is not None or len(records) >= 4:
                        mark_error = '巢狀或多餘的 BEGIN'
                    else:
                        active, counts = pid, collections.Counter()
                        workers = collections.defaultdict(collections.Counter)
                elif active != pid:
                    mark_error = '未配對或跨執行緒的 END'
                else:
                    records.append(dict(sorted(counts.items())))
                    worker_records.append({role: dict(sorted(row.items())) for role, row in sorted(workers.items())})
                    active = None
            if not markers and active is not None:
                # 標記仍由同一協調執行緒發出，區段內彙總所有受追蹤執行緒。
                name = names.get(regs.orig_rax, f'sys_{regs.orig_rax}')
                if name == 'futex': name += f'_{regs.rsi & 127}'
                counts[name] += 1
                if pid not in roles:
                    try:
                        with open(f'/proc/{pid}/comm') as comm:
                            roles[pid] = comm.read().strip()
                    except FileNotFoundError:
                        roles[pid] = '已結束'
                role = roles[pid]
                if role.startswith(('serialwrap-rx-', 'serialwrap-sess', 'serialwrap-cons')):
                    workers[role][name] += 1
    elif event == 3:
        new = c.c_ulonglong()
        ptr(0x4201, pid, 0, c.addressof(new))
        live.add(new.value)
        newborn.add(new.value)
    elif event:
        # TRACEEXEC 等 ptrace event stop 不是子程序收到的訊號。
        pass
    elif sig == signal.SIGSTOP and pid in newborn:
        newborn.discard(pid)
    else:
        # 一般 signal-delivery stop（包含真正的 SIGTRAP）必須照原訊號交付。
        deliver = sig
    try: ptr(24, pid, 0, deliver)
    except OSError as e:
        if e.errno != 3: raise
if child_rc != 0:
    print('C6_SYSCALLS ' + json.dumps(records, sort_keys=True))
    raise SystemExit(child_rc if child_rc and child_rc > 0 else 128 - child_rc if child_rc else 1)
if mark_error or active is not None or len(records) != 4:
    raise SystemExit('C6 標記不完整：' + (mark_error or f'完整區段={len(records)}，未結束={active is not None}'))
print('C6_SYSCALLS ' + json.dumps(records, sort_keys=True))

if os.environ.get('C6_TRACE_WORKERS'):
    print('C6_SYSCALL_WORKERS ' + json.dumps(worker_records, sort_keys=True))
