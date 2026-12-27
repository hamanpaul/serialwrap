"""第二輪成果與隔離回歸；只用記憶體假板及拋棄式資料。"""
from __future__ import annotations

import base64
import copy
import re
import threading
from types import SimpleNamespace

import pytest

from scripts.rust.bench_v053 import rig, runner, scenarios, verify

pytestmark = [pytest.mark.posix_only]

# Linux 完整安裝入口應執行的檢查；不依賴受測回應宣告自己的分母。
CHECKS = ('python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path',
          'other_serialwrap_installs', 'dialout', 'serialwrap_minicom_on_path',
          'jq_on_path', 'minicom_on_path', 'systemd', 'supervision_mode', 'single_daemon',
          'endpoint_reachable', 'daemon_code_current', 'wal_dir', 'wal_writable',
          'profile_bootloader_prompts', 'profile_template_fields', 'devices',
          'wsl_systemd', 'version_pairing')


def doctor_ok():
    return {'ok': True, 'checks': [{'check': c, 'ok': True, 'detail': '3.12.3'} for c in CHECKS]}


@pytest.mark.parametrize('name', CHECKS)
@pytest.mark.process_rpc
def test_doctor_requires_every_linux_check(name):
    r = doctor_ok()
    verify.doctor(r)
    r['checks'] = [c for c in r['checks'] if c['check'] != name]
    with pytest.raises(RuntimeError):
        verify.doctor(r)


@pytest.mark.parametrize('name', ['dialout', 'wal_writable', 'supervision_mode', 'single_daemon'])
@pytest.mark.process_rpc
def test_required_doctor_failure_cannot_be_self_declared_advisory(name):
    r = doctor_ok()
    next(c for c in r['checks'] if c['check'] == name).update(ok=False, advisory=True)
    with pytest.raises(RuntimeError):
        verify.doctor(r)


@pytest.mark.process_rpc
def test_ready_sessions_reject_swapped_devices():
    rows = [{'com': f'COM{i}', 'state': 'READY', 'device_by_id': f'usb-fake{i}'} for i in range(2)]
    verify.sessions({'ok': True, 'sessions': rows}, 2, ['usb-fake0', 'usb-fake1'])
    rows[0]['device_by_id'], rows[1]['device_by_id'] = rows[1]['device_by_id'], rows[0]['device_by_id']
    with pytest.raises(RuntimeError):
        verify.sessions({'ok': True, 'sessions': rows}, 2, ['usb-fake0', 'usb-fake1'])


@pytest.mark.process_rpc
def test_wal_tail_uses_snapshot_and_rejects_false_current_seq():
    rows = [{'seq': i} for i in range(1, 101)]
    params = verify.wal_tail_params({'ok': True, 'seq': 100}, rows)
    assert params == {'from_seq': 80, 'to_seq': 100, 'limit': 1000}
    with pytest.raises(RuntimeError):
        verify.wal_tail_params({'ok': True, 'seq': 1000000}, rows)
    with pytest.raises(RuntimeError):
        verify.wal_result({'ok': True, 'records': []}, 'wal.range', params, rows)


def board_output(n):
    # 直接用原假板分塊，不配置或開啟 PTY。
    b = SimpleNamespace(out=bytearray(), flood_left=n, tail=b'')
    boards = object.__new__(rig.Boards)
    out = bytearray()
    while b.flood_left:
        boards._refill(b)
        out.extend(b.out)
        b.out.clear()
    return bytes(out)


@pytest.mark.process_rpc
def test_cat_crosses_refill_boundary_and_rejects_one_missing_byte():
    data = board_output(1000000)
    def cmd(data):
        return {'status': 'done', 'partial': False, 'stdout': data.decode().replace('\r\n', '\n')}
    verify.command(cmd(data), 'cat 1000000')
    with pytest.raises(RuntimeError):
        verify.command(cmd(data[:65536] + data[65537:]), 'cat 1000000')


def capture_baseline(rows, cmd_id='x', from_seq=1):
    """重播 Python 的逐塊清理與 capture API，不另寫淘汰或分頁算法。"""
    from sw_core.constants import BG_CAPTURE_MAX_BYTES
    from sw_core.session_manager import BackgroundCapture, SessionManager, clean_text
    cap = BackgroundCapture(cmd_id, 'session', from_seq, 1.0, '', status='done')
    for row in rows:
        if row.get('dir') != 'RX' or row.get('com') != 'COM0':
            continue
        chunk = clean_text(base64.b64decode(row['payload_b64']).decode('utf-8', 'replace'))
        if chunk:
            cap.add_chunk(chunk, BG_CAPTURE_MAX_BYTES)
            cap.last_seq = row['seq']
    manager = object.__new__(SessionManager)
    manager._lock = threading.RLock()
    manager._background = {cmd_id: cap}
    pages, cursor = [], 0
    while True:
        page = manager.get_background_result(cmd_id, from_chunk=cursor, limit=200)
        pages.append(page)
        if not page['chunks']:
            return pages
        cursor = page['next_chunk']


def rx_rows(data, offset=0, size=8192):
    return [{'seq': offset+i//size+1, 'dir': 'RX', 'com': 'COM0',
             'payload_b64': base64.b64encode(data[i:i+size]).decode()}
            for i in range(0, len(data), size)]


@pytest.mark.process_rpc
def test_capture_accepts_contract_eviction_but_rejects_wrong_tail_and_cursor():
    data = b'cat 10000000\r\n' + board_output(10000000) + rig.PROMPT
    rows = rx_rows(data)
    # 清理後的空塊不占 chunk，也不能推進 last_seq。
    rows.append({**rows[-1], 'seq': rows[-1]['seq']+1, 'payload_b64': 'Bw=='})
    pages = capture_baseline(rows)
    verify.capture(pages, rows, 'x')
    first = pages[0]
    for key, value in [('next_chunk', first['next_chunk']+1),
                       ('dropped_chunks', first['dropped_chunks']+1), ('lost', False),
                       ('from_seq', 2), ('last_seq', rows[-1]['seq']),
                       ('chunks', first['chunks'][:-1] + ['wrong'])]:
        bad = copy.deepcopy(pages)
        bad[0][key] = value
        with pytest.raises(RuntimeError):
            verify.capture(bad, rows, 'x')


@pytest.mark.parametrize(('start', 'end'), [(0, 100), (99, 1000000)])
@pytest.mark.process_rpc
def test_capture_rejects_sequence_range_outside_actual_work(start, end):
    rows = rx_rows(b'A', offset=99)
    pages = capture_baseline(rows, from_seq=100)
    for page in pages:
        page.update(from_seq=start, last_seq=end)
    with pytest.raises(RuntimeError):
        verify.capture(pages, rows, 'x')


@pytest.mark.parametrize(('start', 'valid'), [(90, False), (91, True), (98, True), (99, False)])
@pytest.mark.process_rpc
def test_capture_start_is_after_watermark_and_at_or_before_command_tx(start, valid):
    rows = [{'seq': 98, 'dir': 'TX', 'com': 'COM0', 'cmd_id': 'x'}, *rx_rows(b'A', offset=99)]
    pages = capture_baseline(rows, from_seq=start)
    if valid:
        verify.capture(pages, rows, 'x', before_seq=90)
    else:
        with pytest.raises(RuntimeError):
            verify.capture(pages, rows, 'x', before_seq=90)


@pytest.mark.process_rpc
def test_capture_accepts_rx_logged_before_confirmed_tx():
    # UART 已送出，但 reader 可在 writer 追加確認 TX WAL 前先記錄 RX。
    rows = [*rx_rows(b'A', offset=99),
            {'seq': 101, 'dir': 'TX', 'com': 'COM0', 'cmd_id': 'x'}]
    pages = capture_baseline(rows, from_seq=100)
    verify.capture(pages, rows, 'x', before_seq=99)
    for start, end in ((99, 100), (101, 100), (100, 101)):
        bad = copy.deepcopy(pages)
        for page in bad:
            page.update(from_seq=start, last_seq=end)
        with pytest.raises(RuntimeError):
            verify.capture(bad, rows, 'x', before_seq=99)


@pytest.mark.parametrize('n', [1_000_000, 4_000_000])
@pytest.mark.process_rpc
def test_big_output_uses_baseline_window_after_full_sender_and_wal(tmp_path, monkeypatch, n):
    from sw_core.session_manager import SessionManager
    from sw_core.uart_io import UARTBridge
    data = f'cat {n}\r\n'.encode() + board_output(n) + rig.PROMPT
    bridge = UARTBridge('COM0', 'unused', SimpleNamespace(), None)
    bridge._append_rx_text(data)
    manager = object.__new__(SessionManager)
    # BC-22：必要 post-TX RX 遭修剪須 partial；已知字面 prompt 即使同行也裁掉。
    stdout = manager._extract_command_stdout(bridge.rx_text_from(0), f'cat {n}', re.escape(rig.PROMPT.decode()) + r'$')
    assert 0 < len(stdout) < 131072
    assert rig.PROMPT.decode() not in stdout
    assert bridge._rx_trimmed > 0
    ctx = scenarios.Ctx('rx_full', 'base', tmp_path, tmp_path, {},
                        {'rx_full_mb': 1, 'rx_bigout_mb': n/1e6})
    boards = SimpleNamespace(boards=[SimpleNamespace(sent_total=0, log=[])])
    monkeypatch.setattr(ctx, 'boards', lambda *_: boards)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(sock='unused'))
    monkeypatch.setattr(rig, 'RpcConn', lambda *_: SimpleNamespace(close=lambda: None))
    stored = []
    monkeypatch.setattr(verify, 'wal_rows', lambda *_: list(stored))
    def measure(c, d, b, start, count, done=None):
        if done is None:
            return 1.0
        start()
        stored.extend(rx_rows(data))
        b.boards[0].sent_total += len(data)
        b.boards[0].log.append((f'cat {n}', 0, 1))
        return 2.0
    monkeypatch.setattr(scenarios, '_rx_cpu_per_mb', measure)
    result = {'status': 'done', 'partial': True, 'stdout': stdout}
    monkeypatch.setattr(scenarios, 'run_cmd', lambda *_, **__: result)
    assert scenarios.rx_full(ctx)['guard.cmd_bigout_cpu_ms_per_mb'] == 2.0
    # 全量 WAL 和視窗尾段缺一不可。
    for corrupt in ('stdout', 'wal', 'sender', 'partial', 'prompt'):
        stored.clear()
        def broken_measure(*args, **kwargs):
            value = measure(*args, **kwargs)
            if kwargs.get('done') is not None:
                if corrupt == 'wal':
                    stored[0]['payload_b64'] = base64.b64encode(b'wrong').decode()
                elif corrupt == 'sender':
                    boards.boards[0].sent_total -= 1
            return value
        monkeypatch.setattr(scenarios, '_rx_cpu_per_mb', broken_measure)
        result['stdout'] = (stdout[:-1] if corrupt == 'stdout' else
                            stdout + rig.PROMPT.decode() if corrupt == 'prompt' else stdout)
        result['partial'] = corrupt != 'partial'
        with pytest.raises(RuntimeError):
            scenarios.rx_full(ctx)


@pytest.mark.parametrize(('remaining', 'last', 'valid'), [(15, 30, False), (31, 30, True), (31, 32, False)])
@pytest.mark.process_rpc
def test_bootquiet_covers_last_sent_byte(tmp_path, monkeypatch, remaining, last, valid):
    ctx = scenarios.Ctx('rx_bootquiet', 'base', tmp_path, tmp_path, {}, {'rx_seconds': 30})
    b = SimpleNamespace(last_sent_mono=100+last)
    boards = SimpleNamespace(boards=[b], send=lambda *_: None, flood=lambda *_: None)
    monkeypatch.setattr(ctx, 'boards', lambda *_, **__: boards)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(rpc=lambda *_: {
        'ok': True, 'sessions': [{'boot_quiet_remaining_s': remaining}]}))
    monkeypatch.setattr(scenarios.time, 'sleep', lambda _: None)
    monkeypatch.setattr(scenarios.time, 'monotonic', lambda: 100)
    monkeypatch.setattr(scenarios, '_rx_cpu_per_mb', lambda c, d, b, start, n: (start(), 1.0)[1])
    if valid:
        assert scenarios.rx_bootquiet(ctx)['rx.cpu_ms_per_mb.bootquiet'] == 1.0
    else:
        with pytest.raises(RuntimeError, match='靜默窗'):
            scenarios.rx_bootquiet(ctx)


@pytest.mark.process_rpc
def test_console_rejects_foreign_pty_before_open_or_setraw(monkeypatch):
    d = SimpleNamespace(pid=999999999, rpc=lambda *_: {'ok': True, 'vtty': '/dev/pts/123'})
    monkeypatch.setattr(scenarios.os, 'open', lambda *_: pytest.fail('外部 PTY 不可開啟'))
    monkeypatch.setattr(scenarios.tty, 'setraw', lambda *_: pytest.fail('外部 PTY 不可 setraw'))
    with pytest.raises(RuntimeError):
        scenarios.Console(d)


@pytest.mark.process_rpc
def test_namespace_script_requires_private_devpts():
    assert 'devpts' in runner.NS_SCRIPT and 'newinstance' in runner.NS_SCRIPT
    assert 'set -e' in runner.NS_SCRIPT


@pytest.mark.parametrize('fault', [None, 'duplicate', 'evicted', 'early_start', 'late_end', 'payload'])
@pytest.mark.process_rpc
def test_capture_scenario_finishes_full_work_before_memory_sample(tmp_path, monkeypatch, fault):
    n = 10_000_000
    if fault == 'payload':
        original = rig.Boards._refill
        def wrong_refill(self, board):
            original(self, board)
            board.out[:] = board.out.replace(b'wlan0', b'xxxxx')
        monkeypatch.setattr(rig.Boards, '_refill', wrong_refill)
    data = f'cat {n}\r\n'.encode() + board_output(n) + rig.PROMPT
    board = SimpleNamespace(sent_total=0, log=[])
    boards = SimpleNamespace(boards=[board], idle=lambda _: True)
    ctx = scenarios.Ctx('memory_capture5', 'base', tmp_path, tmp_path, {}, {'capture_n': 5, 'capture_mb': 10})
    monkeypatch.setattr(ctx, 'boards', lambda *_: boards)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(sock='unused'))
    monkeypatch.setattr(rig, 'wait_wal_quiet', lambda *_: None)
    stored, captures, reads, count = [], {}, [], []
    def send(*_, **__):
        offset = stored[-1]['seq'] if stored else 0
        cmd_id = 'x' if fault == 'duplicate' else f'capture-{len(count)}'
        tx = {'seq': offset+1, 'dir': 'TX', 'com': 'COM0', 'cmd_id': cmd_id,
              'payload_b64': base64.b64encode(f'cat {n}\n'.encode()).decode()}
        rows = rx_rows(data, offset=offset+1)
        stored.extend([tx, *rows])
        captures[cmd_id] = capture_baseline(rows, cmd_id, from_seq=offset+1)
        if fault == 'early_start' and count:
            for page in captures[cmd_id]:
                page['from_seq'] = 1
        if fault == 'late_end':
            for page in captures[cmd_id]:
                page['last_seq'] += 1000000
        board.sent_total += len(data)
        board.log.append((f'cat {n}', 0, 1))
        count.append(cmd_id)
        return {'ok': True, 'cmd_id': cmd_id}
    monkeypatch.setattr(scenarios, 'run_cmd', send)
    monkeypatch.setattr(scenarios, 'wait_command', lambda *_, **__: {'status': 'done'})
    monkeypatch.setattr(verify, 'wal_rows', lambda *_: list(stored))
    monkeypatch.setattr(verify, 'rx_bytes', lambda *_: len(count)*len(data))
    class Conn:
        def __init__(self, *_):
            pass
        def close(self):
            pass
        def call(self, method, params):
            cmd_id, cursor = params['cmd_id'], params['from_chunk']
            reads.append((len(count), cmd_id))
            if fault == 'evicted' and len(count) == 5 and cmd_id != count[-1]:
                return {'ok': False, 'error_code': 'CMD_NOT_FOUND', 'cmd_id': cmd_id}
            return next(copy.deepcopy(p) for p in captures[cmd_id] if p['from_chunk'] == cursor)
    monkeypatch.setattr(rig, 'RpcConn', Conn)
    def sample(*_):
        assert len(count) == len(set(count)) == 5 and board.sent_total == 5*len(data)
        assert {cmd_id for total, cmd_id in reads if total == 5} == set(count)
        assert fault is None, '損壞的 capture 不可產生記憶體數字'
        return {'memory.rss_kb.capture5': 123.0}
    monkeypatch.setattr(scenarios, '_mem_values', sample)
    if fault is None:
        assert scenarios.memory_capture5(ctx) == {'memory.rss_kb.capture5': 123.0}
    else:
        with pytest.raises(RuntimeError):
            scenarios.memory_capture5(ctx)


@pytest.mark.parametrize('n', [1_000_000, 2_000_000, 4_000_000, 10_000_000])
@pytest.mark.process_rpc
def test_cat_wal_rejects_same_length_fixed_row_corruption(monkeypatch, n):
    good = f'cat {n}\r\n'.encode() + board_output(n) + rig.PROMPT
    assert verify.cat_transfer(rx_rows(good), n) == good
    original = rig.Boards._refill
    def wrong_refill(self, board):
        original(self, board)
        board.out[:] = board.out.replace(b'wlan0', b'xxxxx')
    monkeypatch.setattr(rig.Boards, '_refill', wrong_refill)
    bad = f'cat {n}\r\n'.encode() + board_output(n) + rig.PROMPT
    assert len(bad) == len(good) and bad != good
    rows = rx_rows(bad)
    # capture 與 WAL 一致仍不足：固定負載也必須獨立核對。
    verify.capture(capture_baseline(rows), rows, 'x')
    with pytest.raises(RuntimeError, match='cat 全量 WAL'):
        verify.cat_transfer(rows, n)


@pytest.mark.posix_pty
@pytest.mark.process_rpc
def test_console_private_devpts_accepts_owned_master_then_rejects_stale():
    import os
    import subprocess
    import sys
    if not runner.pidns_available():
        pytest.skip('環境無私有 devpts namespace，量測同樣拒收')
    code = '''
import os, pty
from types import SimpleNamespace
from scripts.rust.bench_v053.scenarios import Console
master, slave = pty.openpty()
path = os.ttyname(slave)
d = SimpleNamespace(pid=os.getpid(), rpc=lambda *_: {'ok': True, 'vtty': path})
c = Console(d, drain=False)
c.close()
os.close(master)
os.close(slave)
try:
    Console(d, drain=False)
except RuntimeError:
    print('owned-ok stale-rejected')
else:
    raise AssertionError('過期 PTY 仍可開啟')
'''
    env = {**os.environ, 'SW_BENCH_HOST_DEVPTS': str(os.stat('/dev/pts').st_dev)}
    p = subprocess.run(['unshare', *runner.NS_FLAGS, 'sh', '-c', runner.NS_SCRIPT, 'sh',
                        sys.executable, '-c', code], env=env, text=True, capture_output=True, timeout=15)
    assert p.returncode == 0, p.stderr
    assert p.stdout.strip() == 'owned-ok stale-rejected'


@pytest.mark.parametrize('name', ['idle_console1', 'command_echo', 'mixed_main'])
@pytest.mark.process_rpc
def test_host_console_never_falls_back_when_private_namespace_is_unavailable(tmp_path, monkeypatch, name):
    monkeypatch.setattr(runner, 'pidns_available', lambda: False)
    monkeypatch.setattr(runner.subprocess, 'Popen', lambda *_, **__: pytest.fail('不得啟動未隔離 console'))
    result = runner.WorkerRunner(tmp_path, tmp_path, {}, tmp_path)('base', 'host', name, 0, False)
    assert result.values == {} and 'namespace' in ''.join(result.errors)


@pytest.mark.process_rpc
def test_mount_failure_stops_before_worker_execution(tmp_path):
    import os
    import subprocess
    mount = tmp_path / 'mount'
    mount.write_text('#!/bin/sh\nexit 32\n')
    mount.chmod(0o755)
    sentinel = tmp_path / 'worker-started'
    p = subprocess.run(['sh', '-c', runner.NS_SCRIPT, 'sh', '/usr/bin/touch', str(sentinel)],
                       env={**os.environ, 'PATH': f'{tmp_path}:/usr/bin:/bin'}, capture_output=True, timeout=5)
    assert p.returncode == 32 and not sentinel.exists()


@pytest.mark.process_rpc
def test_namespace_has_disposable_systemd_marker_without_host_manager_socket():
    import subprocess
    import sys
    if not runner.pidns_available():
        pytest.skip('環境無私有 namespace，量測同樣拒收')
    code = '''
from pathlib import Path
assert Path('/run/systemd/system').is_dir(), '缺少拋棄式 systemd 存在標記'
assert not Path('/run/systemd/private').exists(), '不可存取主機 systemd socket'
'''
    p = subprocess.run(['unshare', *runner.NS_FLAGS, 'sh', '-c', runner.NS_SCRIPT, 'sh',
                        sys.executable, '-c', code], text=True, capture_output=True, timeout=15)
    assert p.returncode == 0, p.stderr


@pytest.mark.process_rpc
def test_namespace_script_succeeds_with_empty_run():
    import subprocess
    import sys
    # 能力探測不執行受測 NS_SCRIPT，避免待修缺陷讓成功測試被略過。
    probe = subprocess.run(['unshare', *runner.NS_FLAGS, 'true'], capture_output=True, timeout=15)
    if probe.returncode:
        pytest.skip('環境無私有 namespace，量測同樣拒收')
    code = "from pathlib import Path; assert Path('/run/user').is_dir(); assert Path('/run/systemd/system').is_dir(); assert not Path('/run/host-sentinel').exists(); assert not Path('/run/systemd/private').exists()"
    script = 'set -e; mount -t tmpfs tmpfs /run; touch /run/host-sentinel; ' + runner.NS_SCRIPT
    p = subprocess.run(['unshare', *runner.NS_FLAGS, 'sh', '-c', script, 'sh',
                        sys.executable, '-c', code], text=True, capture_output=True, timeout=15)
    assert p.returncode == 0, p.stderr
