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
child_rc = None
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
            marker = None
            if regs.orig_rax == 1 and regs.rdi == 2 and regs.rdx < 256:
                data = read(pid, regs.rsi, regs.rdx)
                if b'C6_TRACE_BEGIN' in data: marker = 'begin'
                if b'C6_TRACE_END' in data: marker = 'end'
            if marker == 'begin':
                assert active is None
                active, counts = pid, collections.Counter()
            elif marker == 'end':
                assert active == pid
                records.append(dict(sorted(counts.items())))
                active = None
            elif active == pid:
                name = names.get(regs.orig_rax, f'sys_{regs.orig_rax}')
                if name == 'futex': name += f'_{regs.rsi & 127}'
                counts[name] += 1
    elif event == 3:
        new = c.c_ulonglong()
        ptr(0x4201, pid, 0, c.addressof(new))
        live.add(new.value)
    elif sig not in (signal.SIGTRAP, signal.SIGSTOP):
        deliver = sig
    try: ptr(24, pid, 0, deliver)
    except OSError as e:
        if e.errno != 3: raise
print('C6_SYSCALLS ' + json.dumps(records, sort_keys=True))
if child_rc != 0:
    raise SystemExit(child_rc if child_rc and child_rc > 0 else 128 - child_rc if child_rc else 1)
assert len(records) == 4, records
