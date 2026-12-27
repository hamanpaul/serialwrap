"""E14 單次參考的基準、分母與失敗保留；不啟動受測行程。"""
from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from scripts.rust.bench_v053 import reference

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]


def test_reference_plan_covers_e6_with_the_required_baselines():
    rows = {row[0]: row for row in reference.ROWS}
    assert set(rows) == {
        'command_extra', 'command_total', 'command_16k', 'console_echo',
        'rx_full', 'window131072', 'events160', 'longline', 'rx_115200', 'rx_bootquiet',
    }
    for name, row in rows.items():
        assert row[1] == ('branch_start' if name in {'rx_115200', 'rx_bootquiet'} else 'v052')
    assert rows['window131072'][2:5] == ('rx_full', 'guard.cmd_bigout_cpu_ms_per_mb', 'CPU ms/MB')


def test_reference_keeps_one_sample_per_side_and_reuses_branch_rx(tmp_path):
    calls = []
    def worker(side, variant, scenario, round_idx, warmup):
        calls.append((side, variant, scenario, round_idx, warmup))
        return SimpleNamespace(values={'value': 2.0}, errors=[], load=[1.0], extras={})
    prior = {'samples': {name: {'base': {'values': {}, 'errors': []}, 'cand': {'values': {}, 'errors': []}}
                         for name in ('rx_115200', 'rx_bootquiet')}}
    raw = reference.collect(worker, prior, tmp_path / 'raw.json')
    expected = {'command_latency', 'command_16k', 'command_echo', 'rx_full', 'e6_events', 'e6_longline'}
    assert calls == [(side, 'host', name, 0, False)
                     for name in reference.SCENARIO_ORDER for side in ('base', 'cand')]
    assert set(reference.SCENARIO_ORDER) == expected
    assert len(calls) == 12
    assert raw['samples']['rx_115200']['samples'] == prior['samples']['rx_115200']
    assert raw['samples']['rx_bootquiet']['baseline'] == 'branch_start'
    assert raw['status'] == 'INSUFFICIENT'
    assert json.loads((tmp_path / 'raw.json').read_text()) == raw


def test_reference_retains_errors_and_never_reports_pass(tmp_path):
    def worker(*args):
        return SimpleNamespace(values={}, errors=['負載驗證失敗'], load=[], extras={})
    prior = {'samples': {name: {'base': {'values': {}, 'errors': []}, 'cand': {'values': {}, 'errors': []}}
                         for name in ('rx_115200', 'rx_bootquiet')}}
    raw = reference.collect(worker, prior, tmp_path / 'raw.json')
    summary = reference.summarize(raw)
    assert summary['status'] == 'INSUFFICIENT'
    assert summary['errors']
    assert all(row['ratio'] is None for row in summary['metrics'])


def test_reference_stops_immediately_on_resource_exhaustion(tmp_path):
    calls = []
    def worker(*args):
        calls.append(args)
        return SimpleNamespace(values={}, errors=['Resource temporarily unavailable (os error 11)'],
                               load=[], extras={})
    with pytest.raises(RuntimeError, match='Resource temporarily unavailable'):
        reference.collect(worker, {'samples': {}}, tmp_path / 'raw.json')
    assert len(calls) == 1
    assert json.loads((tmp_path / 'raw.json').read_text())['samples']['command_latency']['samples']['base']['errors']


def test_supplemental_workload_has_160_regex_rules_and_64k_lines():
    rules = reference.event_rules()
    assert len(rules) == 161  # 160 條負載規則另加一條只命中一次的 canary。
    assert len({r['name'] for r in rules}) == len(rules)
    assert all(r['pattern']['kind'] == 'regex' for r in rules)
    assert rules[0]['max_fires'] == 1
    line = reference.long_row()
    assert len(line) == 65536
    assert line.endswith(b'\r\n') and b'\n' not in line[:-2]


@pytest.mark.parametrize('damage', ['missing_rule', 'drop', 'missing_canary', 'failed_handler'])
def test_event_reference_rejects_incomplete_workload(tmp_path, damage):
    rows = [{'type': 'rule_loaded', 'rule_id': f'bench.r{i:03d}'} for i in range(161)]
    rows.append({'type': 'fire_completed', 'rule_id': 'bench.r000'})
    if damage == 'missing_rule':
        rows.pop(1)
    elif damage == 'drop':
        rows.append({'type': 'event_dropped'})
    elif damage == 'missing_canary':
        rows.pop()
    else:
        rows.append({'type': 'fire_failed'})
    ctx = SimpleNamespace(env={'SERIALWRAP_EVENTS_RUNTIME_DIR': str(tmp_path)}, extras={})
    (tmp_path / 'events.ndjson').write_text('\n'.join(json.dumps(r) for r in rows))
    with pytest.raises(RuntimeError):
        reference.event_report(ctx)
