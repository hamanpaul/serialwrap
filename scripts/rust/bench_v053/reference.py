"""E14 單次 E6 參考；保留原始資料與 INSUFFICIENT，不呼叫正式 judge。"""
from __future__ import annotations

import argparse
import base64
import json
import random
import re
import subprocess
import threading
import time
from pathlib import Path
from types import SimpleNamespace

from . import identity, rig, runner, scenarios as S, verify
from .params import PARAMS_FULL

# 每列明列指定基準；視窗與全速 RX 由同一個既有 worker 產生，避免重複量測。
ROWS = (
    ('command_extra', 'v052', 'command_latency', 'command.extra_latency_ms', 'ms'),
    ('command_total', 'v052', 'command_latency', 'command.total_p50_ms', 'ms'),
    ('command_16k', 'v052', 'command_16k', 'guard.cmd16k_cpu_ms', 'CPU ms/命令'),
    ('console_echo', 'v052', 'command_echo', 'guard.console_echo_ms', 'ms'),
    ('rx_full', 'v052', 'rx_full', 'guard.rx_fullspeed_cpu_ms_per_mb', 'CPU ms/MB'),
    ('window131072', 'v052', 'rx_full', 'guard.cmd_bigout_cpu_ms_per_mb', 'CPU ms/MB'),
    ('events160', 'v052', 'e6_events', 'e6.events_cpu_ms_per_mb', 'CPU ms/MB'),
    ('longline', 'v052', 'e6_longline', 'e6.longline_cpu_ms_per_mb', 'CPU ms/MB'),
    ('rx_115200', 'branch_start', 'rx_115200', 'rx.cpu_ms_per_mb.baud115200', 'CPU ms/MB'),
    ('rx_bootquiet', 'branch_start', 'rx_bootquiet', 'rx.cpu_ms_per_mb.bootquiet', 'CPU ms/MB'),
)
# 負載送完後才送的唯一標記；canary 只匹配它，比對依序進行，完成即代表前面都已比對。
TAIL_MARK = b'E6-TAIL-5f0c2d71'
SCENARIO_ORDER = tuple(dict.fromkeys(row[2] for row in ROWS if row[1] == 'v052'))


def long_row():
    """沿用先前 E6 的固定種子，建立 64 KiB 長行遮罩負載。"""
    words = ['alpha', 'beta', 'gamma', 'delta', 'wlan0:', 'STA', 'aa:bb:cc:dd:ee:ff',
             'associated', '(aid', '1)', 'kernel', '[12345.678901]', 'ok', '0x1f4a']
    rnd = random.Random(20261224)
    out = bytearray()
    while len(out) < 65534 - 20:
        out += rnd.choice(words).encode() + b' '
    return bytes(out) + b'.' * (65534 - len(out)) + b'\r\n'


def event_rules():
    """沿用 E6 的 160 條 regex，另加只命中一次的 canary。"""
    patterns = [(TAIL_MARK.decode(), '')]
    patterns += [(rf'module_{i}: (?:oops|BUG|panic) at 0x[0-9a-f]{{8}}', '') for i in range(60)]
    patterns += [(rf'wlan0: STA ([0-9a-f]{{2}}(?::[0-9a-f]{{2}}){{5}}) IEEE 802\.11: (?:deauth|disassoc) \(reason {i}\)', '')
                 for i in range(40)]
    patterns += [(rf'\b(?:error|failed|failure|timeout|denied)_{i}\b', 'i') for i in range(30)]
    patterns += [(rf'\b192\.168\.\d+\.1:{50000 + i}\b', '') for i in range(30)]
    rules = [{'schema_version': 1, 'owner': 'bench', 'name': f'r{i:03d}', 'kind': 'tool',
              'selectors': ['COM0'], 'pattern': {'kind': 'regex', 'value': p, 'flags': f},
              'handler': {'exec': ['/bin/true']}} for i, (p, f) in enumerate(patterns)]
    rules[0]['max_fires'] = 1
    return rules


def wait_tail(path, limit_s=120.0):
    """等尾端標記的 canary 完成；不以 CPU 變少推測佇列已排空。"""
    deadline = time.monotonic() + limit_s
    while True:
        text = path.read_text() if path.exists() else ''
        # 最後一行可能還在寫，只看完整行。
        if any(r.get('type') == 'fire_completed' and r.get('rule_id') == 'bench.r000'
               for r in map(json.loads, text.split('\n')[:-1])):
            return
        if time.monotonic() > deadline:
            raise RuntimeError('事件比對佇列未排空')
        time.sleep(0.05)


def event_report(ctx):
    rows = [json.loads(line) for line in (Path(ctx.env['SERIALWRAP_EVENTS_RUNTIME_DIR']) / 'events.ndjson').read_text().splitlines()]
    loaded = [r['rule_id'] for r in rows if r['type'] == 'rule_loaded']
    dropped = [r for r in rows if r['type'] == 'event_dropped']
    failed = [r for r in rows if r['type'] in ('rule_load_failed', 'fire_failed', 'fire_timeout')]
    canary = [r for r in rows if r['type'] == 'fire_completed' and r.get('rule_id') == 'bench.r000']
    ctx.extras.update(rules_loaded=len(loaded), event_dropped=dropped, event_failed=failed, canary_completed=len(canary))
    verify.require(set(loaded) == {f'bench.r{i:03d}' for i in range(161)} and len(loaded) == 161,
                   '160 條規則及 canary 載入不完整', loaded)
    verify.require(not dropped and not failed and len(canary) == 1, '事件佇列丟行或 canary 未完成', ctx.extras)


@S.scenario('e6_events')
def events(ctx):
    for rule in event_rules():
        (Path(ctx.env['SERIALWRAP_EVENTS_DIR']) / f"bench.{rule['name']}.json").write_text(json.dumps(rule))
    boards = ctx.boards(1, bauds=230400)
    d = ctx.daemon(1, boards)
    # 收送量與 WAL 由既有量測器檢查；最後再等 matcher 排空，CPU 包含排空成本。
    a = {}
    def start():
        a['snap'] = rig.snap(d.pid)
        boards.flood(0, 690000)
    S._rx_cpu_per_mb(ctx, d, boards, start, 690000)
    boards.send(0, b'\r\n' + TAIL_MARK + b'\r\n')
    wait_tail(Path(ctx.env['SERIALWRAP_EVENTS_RUNTIME_DIR']) / 'events.ndjson')
    dl = rig.delta(a['snap'], rig.snap(d.pid))
    event_report(ctx)
    ctx.extras.update(regex_rules=160, canary_rules=1, rx_bytes=690000)
    return {'e6.events_cpu_ms_per_mb': dl['cpu_ms'] / 0.69}


def verify_longline(result, rows, n):
    """逐位元組核對全量 WAL，再用 Python 基線推導 stdout 的視窗與 partial。"""
    from sw_core.session_manager import SessionManager
    from sw_core.uart_io import UARTBridge
    data = b''.join(base64.b64decode(r['payload_b64']) for r in rows
                    if r.get('dir') == 'RX' and r.get('com') == 'COM0')
    payload = long_row() * (n // 65536)
    verify.require(data == f'cat {n}\r\n'.encode() + payload + rig.PROMPT, '長行 WAL 內容不符')
    bridge = UARTBridge('COM0', 'unused', SimpleNamespace(), None)
    bridge._append_rx_text(data)
    manager = object.__new__(SessionManager)
    expected = manager._extract_command_stdout(bridge.rx_text_from(0), f'cat {n}', re.escape(rig.PROMPT.decode()) + r'$')
    verify.require(result.get('status') == 'done' and not result.get('error_code')
                   and result.get('partial') is (bridge._rx_trimmed > 0) and result.get('stdout') == expected,
                   '長行 stdout 視窗或 partial 不符')
    return bridge._rx_max_chars


@S.scenario('e6_longline')
def longline(ctx):
    rig.ROW = long_row()  # worker 是獨立行程，不改其他情境的假板。
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    n = 8 * 1024 * 1024
    before = verify.wal_rows(ctx.root)
    seq = before[-1]['seq'] if before else 0
    state = {}
    def go():
        try:
            state['cmd'] = S.run_cmd(c, f'cat {n}', timeout_s=300, validate=False)
        except Exception as e:
            state['error'] = repr(e)
    def start():
        state['thread'] = threading.Thread(target=go, daemon=True)
        state['thread'].start()
    v = S._rx_cpu_per_mb(ctx, d, boards, start, n, done=lambda: not state['thread'].is_alive())
    state['thread'].join()
    verify.require('error' not in state and 'cmd' in state, '長行命令未完成', state.get('error'))
    rows = [r for r in verify.wal_rows(ctx.root) if r['seq'] > seq]
    window = verify_longline(state['cmd'], rows, n)
    ctx.extras.update(line_bytes=65536, output_bytes=n, rx_window_chars=window)
    return {'e6.longline_cpu_ms_per_mb': v}


def collect(worker, prior, path, metadata=None):
    raw = dict(metadata or {}, reference_only=True, status='INSUFFICIENT', samples={})
    def save():
        path.write_text(json.dumps(raw, ensure_ascii=False, indent=2) + '\n')
    for name in SCENARIO_ORDER:
        raw['samples'][name] = {'baseline': 'v052', 'samples': {}}
        for side in ('base', 'cand'):
            result = worker(side, 'host', name, 0, False)
            raw['samples'][name]['samples'][side] = {
                'values': result.values, 'errors': result.errors, 'load': result.load, 'extras': result.extras}
            save()
            if any('Resource temporarily unavailable' in e or 'os error 11' in e for e in result.errors):
                raise RuntimeError('Resource temporarily unavailable：停止量測')
    for name in ('rx_115200', 'rx_bootquiet'):
        raw['samples'][name] = {'baseline': 'branch_start', 'samples': prior['samples'][name]}
    save()
    return raw


def summarize(raw):
    out = {'reference_only': True, 'status': 'INSUFFICIENT', 'metrics': [], 'errors': {}}
    for name, baseline, scenario, metric, unit in ROWS:
        samples = raw['samples'][scenario]['samples']
        b, c = (samples[s]['values'].get(metric) for s in ('base', 'cand'))
        errors = {s: list(samples[s]['errors']) for s in ('base', 'cand') if samples[s]['errors']}
        for side, value in (('base', b), ('cand', c)):
            if value is None:
                errors.setdefault(side, []).append(f'缺少必填數值 {metric}')
        if errors:
            out['errors'].setdefault(scenario, {}).update(errors)
        out['metrics'].append(dict(name=name, baseline=baseline, scenario=scenario, metric=metric, unit=unit,
                                   base=b, candidate=c, ratio=c / b if not errors and b and c is not None else None))
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('mode', choices=['run', '_worker'])
    for opt in ('v052-bin', 'candidate-bin', 'branch-bin', 'prior-raw', 'out',
                'scenario', 'bin-dir', 'root', 'result', 'side', 'params', 'bench-root'):
        p.add_argument('--' + opt)
    args = p.parse_args()
    if args.mode == '_worker':
        return runner.worker_main(args)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=False)
    inputs = {label: identity.verify_dir(label, path, identity.pinned('0.5.2') if label == 'v052' else None)
              for label, path in [('v052', args.v052_bin), ('candidate', args.candidate_bin), ('branch_start', args.branch_bin)]}
    prior = json.loads(Path(args.prior_raw).read_text())
    for old, label in [('base', 'branch_start'), ('cand', 'candidate')]:
        verify.require(prior['sha256'][old] == {n: inputs[label][n]['sha256'] for n in identity.EXE_NAMES},
                       '沿用的 RX 樣本與執行檔身分不符')
    metadata = {'inputs': inputs, 'params': PARAMS_FULL, 'source_commit': subprocess.check_output(
        ['git', 'rev-parse', 'HEAD'], text=True).strip(), 'prior_raw': str(Path(args.prior_raw).resolve()),
        'prior_raw_sha256': identity.sha256_file(args.prior_raw),
        'harness_sha256': {n: identity.sha256_file(Path(__file__).with_name(n))
                           for n in ('reference.py', 'runner.py', 'scenarios.py', 'rig.py', 'verify.py')}}
    worker = runner.WorkerRunner(args.v052_bin, args.candidate_bin, PARAMS_FULL, out, keep=True,
                                 worker_module='scripts.rust.bench_v053.reference')
    raw = collect(worker, prior, out / 'raw.json', metadata)
    summary = summarize(raw)
    changed = {label: identity.recheck(info) for label, info in inputs.items()}
    if any(changed.values()):
        summary['errors']['identity_changed'] = changed
    (out / 'summary.json').write_text(json.dumps(summary, ensure_ascii=False, indent=2) + '\n')
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return int(bool(summary['errors']))


if __name__ == '__main__':
    raise SystemExit(main())
