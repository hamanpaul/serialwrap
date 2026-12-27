"""第二輪成果與隔離回歸；只用記憶體假板及拋棄式資料。"""
from __future__ import annotations

import base64
import copy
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


@pytest.mark.process_rpc
def test_capture_accepts_contract_eviction_but_rejects_wrong_tail_and_cursor():
    from sw_core.constants import BG_CAPTURE_MAX_BYTES
    # 保留完整 10 MB 負載，WAL 的每段也就是 capture 的 RX chunk。
    data = b'cat 10000000\r\n' + board_output(10000000) + rig.PROMPT
    chunks = [data[i:i+65536].decode() for i in range(0, len(data), 65536)]
    retained, dropped = list(chunks), 0
    while sum(map(len, retained)) > BG_CAPTURE_MAX_BYTES and len(retained) > 1:
        retained.pop(0)
        dropped += 1
    rows = [{'seq': i+1, 'dir': 'RX', 'com': 'COM0', 'payload_b64': base64.b64encode(c.encode()).decode()}
            for i, c in enumerate(chunks)]
    page = {'ok': True, 'status': 'done', 'cmd_id': 'x', 'error_code': None, 'from_seq': 1,
            'last_seq': len(rows), 'from_chunk': 0, 'next_chunk': len(chunks),
            'dropped_chunks': dropped, 'lost': True, 'chunks': retained}
    verify.capture([page], rows, 'x')
    for key, value in [('next_chunk', len(chunks)+1), ('dropped_chunks', dropped+1),
                       ('lost', False), ('from_seq', 2), ('last_seq', len(rows)-1),
                       ('chunks', retained[:-1] + ['wrong'])]:
        bad = copy.deepcopy(page)
        bad[key] = value
        with pytest.raises(RuntimeError):
            verify.capture([bad], rows, 'x')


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


@pytest.mark.process_rpc
def test_capture_scenario_finishes_full_work_before_memory_sample(tmp_path, monkeypatch):
    n = 10_000_000
    data = f'cat {n}\r\n'.encode() + board_output(n) + rig.PROMPT
    chunks = [data[i:i+65536].decode() for i in range(0, len(data), 65536)]
    rows = [{'seq': i+1, 'dir': 'RX', 'com': 'COM0',
             'payload_b64': base64.b64encode(c.encode()).decode()} for i, c in enumerate(chunks)]
    from sw_core.constants import BG_CAPTURE_MAX_BYTES
    retained, dropped = list(chunks), 0
    while sum(map(len, retained)) > BG_CAPTURE_MAX_BYTES and len(retained) > 1:
        retained.pop(0)
        dropped += 1
    board = SimpleNamespace(sent_total=0, log=[])
    boards = SimpleNamespace(boards=[board], idle=lambda _: True)
    ctx = scenarios.Ctx('memory_capture5', 'base', tmp_path, tmp_path, {}, {'capture_n': 5, 'capture_mb': 10})
    monkeypatch.setattr(ctx, 'boards', lambda *_: boards)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(sock='unused'))
    monkeypatch.setattr(rig, 'wait_wal_quiet', lambda *_: None)
    stored, count = [], []
    def send(*_, **__):
        offset = len(stored)
        stored.extend([{**r, 'seq': r['seq'] + offset} for r in rows])
        board.sent_total += len(data)
        board.log.append((f'cat {n}', 0, 1))
        count.append(1)
        return {'ok': True, 'cmd_id': 'x'}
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
            cursor = params['from_chunk']
            return {'ok': True, 'status': 'done', 'cmd_id': 'x', 'error_code': None,
                    'from_seq': len(stored)-len(rows)+1, 'last_seq': len(stored),
                    'from_chunk': cursor, 'next_chunk': len(chunks),
                    'dropped_chunks': dropped, 'lost': cursor < dropped,
                    'chunks': retained if cursor == 0 else []}
    monkeypatch.setattr(rig, 'RpcConn', Conn)
    def sample(*_):
        assert len(count) == 5 and board.sent_total == 5*len(data)
        return {'memory.rss_kb.capture5': 123.0}
    monkeypatch.setattr(scenarios, '_mem_values', sample)
    assert scenarios.memory_capture5(ctx) == {'memory.rss_kb.capture5': 123.0}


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
