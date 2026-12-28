"""量測成果的拒收回歸；只用替身、拋棄式目錄，不連線真實 daemon。"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from scripts.rust.bench_v053 import isolation, rig, scenarios

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


def fake_cli(tmp_path, output):
    p = tmp_path / 'cli'
    p.write_text(f'#!{sys.executable}\nprint({output!r})\n', encoding='utf-8')
    p.chmod(0o755)
    return str(p)


@pytest.mark.parametrize('output', ['{"ok":false}', '{}', '{"ok":true'])
def test_wall_ms_rejects_false_missing_ok_and_truncated_json(tmp_path, output):
    cli = fake_cli(tmp_path, output)
    rejected = []
    with pytest.raises(RuntimeError):
        scenarios.wall_ms([cli], {'PATH': '/usr/bin:/bin'}, tmp_path, rejected=rejected)
    assert rejected[0]['rc'] == 0 and rejected[0]['stdout'].strip() == output


def test_mgmt_missing_bundle_fails_before_starting_any_process(tmp_path, monkeypatch):
    ctx = scenarios.Ctx('mgmt_main', 'base', tmp_path, tmp_path, {}, {'in_namespace': True})
    monkeypatch.setattr(ctx, 'boards', lambda *_: pytest.fail('缺少安裝包仍開始工作'))
    with pytest.raises(RuntimeError, match='缺少安裝包'):
        scenarios.mgmt(ctx)


def test_setup_json_without_version_directory_is_not_an_install(tmp_path):
    from scripts.rust.bench_v053 import verify

    source = make_bundle(tmp_path / 'source')
    with pytest.raises(RuntimeError, match='版本目錄'):
        verify.install(install_report('install'), tmp_path / 'install', source, 'install')


@pytest.mark.parametrize('reply', [{}, {'ok': False}, {'ok': True, 'command': {}},
                                  {'ok': True, 'command': {'status': 'mystery'}}])
def test_command_poll_does_not_accept_error_or_unknown_terminal(reply):
    class Conn:
        def call(self, method, params):
            return {'ok': True, 'cmd_id': 'x'} if method == 'command.submit' else reply
    with pytest.raises(RuntimeError):
        scenarios.run_cmd(Conn(), 'echo check')


def test_ready_rejects_error_even_with_ready_sessions(tmp_path):
    d = rig.DaemonProc(tmp_path, tmp_path, {}, 1)
    d.rpc = lambda *_: {'ok': False, 'sessions': [{'com': 'COM0', 'state': 'READY'}]}
    with pytest.raises(RuntimeError) as caught:
        d.wait_ready()
    assert '逾時' not in str(caught.value), '錯誤回應必須立即拒收，不能等到逾時才失敗'


def test_wall_uses_cwd_and_validates_after_timer(tmp_path, monkeypatch):
    ticks = iter((0, 2_000_000))
    monkeypatch.setattr(scenarios.time, 'perf_counter_ns', lambda: next(ticks))
    cli = fake_cli(tmp_path, '{"ok":true}')
    def validate(result):
        with pytest.raises(StopIteration):
            next(ticks)
        assert result == {'ok': True}
    assert scenarios.wall_ms([cli], {'PATH': '/usr/bin:/bin'}, tmp_path, validate) == 2.0


def test_wall_rejects_nonzero_exit_and_timeout_with_output(tmp_path):
    cli = fake_cli(tmp_path, '{"ok":true}')
    Path(cli).write_text(f'#!{sys.executable}\nprint("partial", flush=True)\nimport time\ntime.sleep(5)\n')
    with pytest.raises(RuntimeError, match='partial'):
        scenarios.wall_ms([cli], {}, tmp_path, timeout=0.1)
    Path(cli).write_text('#!/bin/sh\necho failure >&2\nexit 3\n')
    with pytest.raises(RuntimeError, match='failure'):
        scenarios.wall_ms([cli], {}, tmp_path)


@pytest.mark.parametrize('reply', [{}, {'ok': True}, {'ok': True, 'pong': False}])
def test_ping_requires_actual_pong(reply):
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError):
        verify.ping(reply)


@pytest.mark.parametrize('reply', [
    {'ok': True, 'pid': 8, 'running': True, 'sessions': 1},
    {'ok': True, 'pid': 7, 'running': False, 'sessions': 1},
    {'ok': True, 'pid': 7, 'running': True, 'sessions': 0},
])
def test_health_checks_identity_and_workload(reply):
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError):
        verify.health(reply, 7, 1)


@pytest.mark.parametrize('reply', [
    {'ok': True, 'sessions': [{'com': 'COM1', 'device_by_id': 'expected'}]},
    {'ok': True, 'sessions': [{'com': 'COM0', 'device_by_id': 'wrong'}]},
    {'ok': True, 'sessions': []},
])
def test_sessions_reject_wrong_com_device_and_count(reply):
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError):
        verify.sessions(reply, 1, ['expected'])


def test_command_total_deadline_is_bounded(monkeypatch):
    class Conn:
        def call(self, method, params):
            return {'ok': True, 'cmd_id': 'x'} if method == 'command.submit' else {'ok': True, 'command': {'status': 'running'}}
    ticks = iter((0, 0, 2))
    monkeypatch.setattr(scenarios.time, 'monotonic', lambda: next(ticks))
    with pytest.raises(RuntimeError, match='deadline'):
        scenarios.run_cmd(Conn(), 'echo x', timeout_s=1, poll_s=0)


@pytest.mark.parametrize('cmd,output', [('echo expected', 'other'), ('cat 16000', 'short')])
def test_done_command_with_wrong_or_truncated_stdout_is_rejected(cmd, output):
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError):
        verify.command({'status': 'done', 'error_code': None, 'partial': False, 'stdout': output}, cmd)


def test_wal_oracle_rejects_empty_wrong_seq_and_wrong_payload(tmp_path):
    from scripts.rust.bench_v053 import verify
    rig.make_wal_template(tmp_path / 'wal', 0.01)
    rows = verify.wal_rows(tmp_path)
    params = {'from_seq': 1, 'limit': 3}
    good = rows[1:4]
    verify.wal_result({'ok': True, 'records': good}, 'wal.range', params, rows)
    for bad in ([], rows[:3], [dict(good[0], payload_b64=''), *good[1:]]):
        with pytest.raises(RuntimeError):
            verify.wal_result({'ok': True, 'records': bad}, 'wal.range', params, rows)
    with pytest.raises(RuntimeError):
        verify.wal_result({'ok': True, 'lines': [], 'returned': 0}, 'log.tail_text', {'selector': 'COM0', 'limit': 50}, rows)


def test_rx_quiet_wal_is_not_proof_of_receipt(tmp_path):
    from scripts.rust.bench_v053 import verify
    (tmp_path / 'wal').mkdir()
    with pytest.raises(RuntimeError, match='實收 0'):
        verify.received(tmp_path, 0, 100)


@pytest.mark.parametrize('runtime', ['', '無法定位 daemon Python runtime', '已退役，不執行 runtime 查詢'])
def test_doctor_rejects_missing_or_skipped_runtime_versions(runtime):
    from scripts.rust.bench_v053 import verify
    checks = [{'check': name, 'ok': True, 'detail': runtime} for name in
              ('python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path', 'endpoint_reachable', 'version_pairing')]
    with pytest.raises(RuntimeError):
        verify.doctor({'ok': True, 'checks': checks})


def test_bundle_requires_manifest_and_referenced_files(tmp_path):
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError, match='清單'):
        verify.bundle(tmp_path)
    (tmp_path / 'release-manifest.json').write_text('{"bundle_version":"0.5.2"}')
    with pytest.raises(RuntimeError, match='SHA256SUMS'):
        verify.bundle(tmp_path)
    (tmp_path / 'SHA256SUMS').write_text('a'*64 + '  missing\n')
    with pytest.raises(RuntimeError, match='摘要不符'):
        verify.bundle(tmp_path)


@pytest.mark.parametrize('key', ['HOME', 'XDG_RUNTIME_DIR', 'SERIALWRAP_WAL_DIR'])
def test_isolation_rejects_dotdot_symlink_and_missing_environment(tmp_path, key):
    import tempfile
    root = Path(tempfile.mkdtemp(prefix='sw.verify.'))
    try:
        env = isolation.make_sandbox(root)
        with pytest.raises(RuntimeError):
            isolation.assert_inside(root, {**env, key: str(root / '../escape')})
        (root / 'escape').symlink_to(tmp_path, target_is_directory=True)
        with pytest.raises(RuntimeError):
            isolation.assert_inside(root, {**env, key: str(root / 'escape')})
        del env[key]
        with pytest.raises(RuntimeError):
            isolation.assert_inside(root, env)
    finally:
        import shutil
        shutil.rmtree(root)


def test_fake_service_tools_and_home_xdg_are_disposable(tmp_path):
    import subprocess
    import tempfile
    root = Path(tempfile.mkdtemp(prefix='sw.verify.'))
    try:
        env = isolation.make_sandbox(root)
        for name in isolation.STUB_TOOLS:
            p = subprocess.run([name, '--version'], env=env, capture_output=True)
            assert p.returncode == 1
        for key in ('HOME', 'TMPDIR', 'XDG_RUNTIME_DIR', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME'):
            assert Path(env[key]).is_relative_to(root)
    finally:
        import shutil
        shutil.rmtree(root)


def make_bundle(root):
    from scripts.rust.bench_v053 import verify
    files = {'bin/serialwrap': 'cli', 'bin/serialwrapd': 'daemon', 'py/bin/python3': 'runtime',
             'py/sw_core/assets/skill/SKILL.md': '技能', 'py/sw_core/assets/skill/SKILL_WINDOWS.md': '技能 Windows',
             'py/sw_core/assets/profiles/default.yaml': 'profiles: {}', 'py/sw_core/__init__.py': ''}
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
    entry = lambda rel: {'path': rel, 'sha256': verify.sha(root / rel)}
    tree = verify.tree_sha(root / 'py/sw_core', 'sw_core/')
    manifest = {'bundle_version': '0.5.2', 'components': {
        'cli': entry('bin/serialwrap'), 'daemon': {'launcher': entry('bin/serialwrapd'),
        'runtime': entry('py/bin/python3'), 'package': {'tree_sha256': tree}},
        'python_cli_delegate': {'tree_sha256': tree}, 'assets': {
        'skill_sha256': verify.sha(root / 'py/sw_core/assets/skill/SKILL.md'),
        'skill_windows_sha256': verify.sha(root / 'py/sw_core/assets/skill/SKILL_WINDOWS.md'),
        'profiles_sha256': verify.tree_sha(root / 'py/sw_core/assets/profiles')}}}
    (root / 'release-manifest.json').write_text(json.dumps(manifest))
    (root / 'SHA256SUMS').write_text(''.join(verify.sha(root / r) + '  ' + r + '\n' for r in files))
    return root


def place_install(source, root):
    import shutil
    dest = root / 'versions/0.5.2'
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(source, dest)
    (root / 'bin').mkdir(exist_ok=True)
    for name in ('serialwrap', 'serialwrapd'):
        p = root / 'bin' / name
        if p.is_symlink():
            p.unlink()
        p.symlink_to(dest / 'bin' / name)
    (root / 'current-release.json').write_text('{"bundle_version":"0.5.2","dir":"versions/0.5.2"}')


def install_report(op):
    return {'ok': True, op: {'ok': True, 'op': op, 'to_version': '0.5.2', 'steps': [
        {'step': s, 'ok': True} for s in ('verify', 'backup_and_switch', 'start_and_verify')]}}


def test_complete_bundle_identity_and_installed_entry_are_verified(tmp_path):
    from scripts.rust.bench_v053 import verify
    source = make_bundle(tmp_path / 'source')
    root = tmp_path / 'install'
    verify.bundle(source, source / 'bin')
    with pytest.raises(RuntimeError, match='版本目錄'):
        verify.install(install_report('install'), root, source, 'install')
    place_install(source, root)
    verify.install(install_report('install'), root, source, 'install')
    (root / 'bin/serialwrap').unlink()
    (root / 'bin/serialwrap').symlink_to(source / 'bin/serialwrap')
    with pytest.raises(RuntimeError, match='入口'):
        verify.install(install_report('update'), root, source, 'update')
    (source / 'bin/serialwrap').write_text('不同 binary')
    with pytest.raises(RuntimeError, match='摘要不符'):
        verify.bundle(source)


@pytest.mark.parametrize('doctor_ok', [True, False])
def test_mgmt_measures_installed_and_external_setup_separately(tmp_path, monkeypatch, doctor_ok):
    import shutil
    import tempfile
    from scripts.rust.bench_v053 import verify
    source = make_bundle(tmp_path / 'source')
    root = Path(tempfile.mkdtemp(prefix='sw.verify.'))
    calls = []
    try:
        env = isolation.make_sandbox(root)
        ctx = scenarios.Ctx('mgmt_main', 'base', source / 'bin', root, env,
                            {'in_namespace': True, 'base_bundle': str(source), 'mgmt_reps': 1})
        monkeypatch.setattr(ctx, 'boards', lambda *_: SimpleNamespace(path=lambda _: str(root / 'fake-board')))
        monkeypatch.setattr(scenarios.time, 'sleep', lambda _: None)
        monkeypatch.setattr(rig.DaemonProc, 'wait_ready', lambda *_: 0)
        def health(*_):
            return {'ok': True, 'pid': 2_000_000_000, 'running': True, 'sessions': 1,
                    'version': '0.5.2', 'wal_path': str(root / 'setup0/wal/raw.wal.ndjson')}
        monkeypatch.setattr(rig, 'rpc_once', health)
        def wall(argv, env, sub, validator, **kwargs):
            calls.append(argv)
            install_root, local = sub / 'install', root / 'bundle'
            isolation.assert_inside(sub, env)
            if argv[1:] == ['setup', '--on-demand']:
                if Path(argv[0]).is_relative_to(local):
                    op = 'update' if (install_root / 'versions').exists() else 'install'
                    place_install(local, install_root)
                    r = install_report(op)
                else:
                    r = {'ok': True, 'setup': {'applied': True, 'mode': 'on-demand', 'pending_sudo': []}}
            elif argv[-2:] == ['daemon', 'start']:
                r = {'ok': True, 'pid': 2_000_000_000}
            elif argv[-2:] == ['daemon', 'stop']:
                r = {'ok': True}
            else:
                assert argv == [str(install_root / 'bin/serialwrap'), 'doctor']
                # 失敗時由一項必要檢查造成；總結與各項檢查必須一致。
                r = {'ok': doctor_ok, 'checks': [{'check': c, 'ok': doctor_ok or c != 'python', 'detail': '3.12.3'} for c in
                     ('python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path', 'endpoint_reachable', 'version_pairing',
                      'dialout', 'wal_writable', 'supervision_mode', 'single_daemon', 'other_serialwrap_installs',
                      'serialwrap_minicom_on_path', 'jq_on_path', 'minicom_on_path', 'systemd', 'daemon_code_current',
                      'wal_dir', 'profile_bootloader_prompts', 'profile_template_fields', 'devices', 'wsl_systemd')]}
            validator(r)
            return 8.0 if Path(argv[0]).is_relative_to(local) else 2.0
        monkeypatch.setattr(scenarios, 'wall_ms', wall)
        values = scenarios.mgmt(ctx)
        assert values['mgmt.setup_rerun_ms'] == 8.0
        assert values['mgmt.setup_installed_ms'] == 2.0
        if doctor_ok:
            assert values['mgmt.doctor_ms'] == 2.0
        else:
            assert 'mgmt.doctor_ms' not in values
            assert 'doctor 必要檢查失敗' in ctx.extras['unreported']['mgmt.doctor_ms']
        setups = [a[0] for a in calls if a[1:] == ['setup', '--on-demand']]
        assert setups == [str(root / 'bundle/bin/serialwrap'), str(root / 'setup0/install/bin/serialwrap'),
                          str(root / 'bundle/bin/serialwrap')]
        assert ctx.cleanup.run() == []
    finally:
        shutil.rmtree(root)


def test_worker_cleanup_failure_removes_all_values(tmp_path, monkeypatch):
    import tempfile
    import shutil
    from scripts.rust.bench_v053 import runner
    root = Path(tempfile.mkdtemp(prefix='sw.verify.'))
    def bad(ctx):
        ctx.cleanup.add(lambda: (_ for _ in ()).throw(RuntimeError('收尾失敗')))
        return {'mgmt.doctor_ms': 1.0}
    monkeypatch.setitem(scenarios.SCENARIOS, 'cleanup_test', bad)
    args = SimpleNamespace(params='{}', root=str(root), scenario='cleanup_test', side='base', bin_dir=str(tmp_path),
                           bench_root=str(tmp_path), result=str(root / 'result.json'))
    try:
        runner.worker_main(args)
        data = json.loads(Path(args.result).read_text())
        assert data['values'] == {}
        assert any('收尾失敗' in e for e in data['errors'])
    finally:
        shutil.rmtree(root)


def test_worker_nonzero_exit_invalidates_even_existing_result(tmp_path, monkeypatch):
    from scripts.rust.bench_v053 import runner
    class Process:
        pid = 2_000_000_000
        returncode = 7
        def __init__(self, argv, **kwargs):
            result = Path(argv[argv.index('--result') + 1])
            result.write_text('{"values":{"startup.ready_ms.s1":1},"errors":[]}')
        def wait(self, *_):
            return self.returncode
        def poll(self):
            return self.returncode
    monkeypatch.setattr(runner.subprocess, 'Popen', Process)
    monkeypatch.setattr(runner.os, 'sync', lambda: None)
    monkeypatch.setattr(isolation, 'find_leftovers', lambda *_, **__: [])
    res = runner.WorkerRunner(tmp_path, tmp_path, {}, tmp_path)('base', 'host', 'startup_s1', 0, False)
    assert res.values == {}
    assert any('rc=7' in e for e in res.errors)


@pytest.mark.parametrize('side', ['base', 'cand'])
def test_missing_bundle_is_reported_before_namespace_probe(tmp_path, monkeypatch, side):
    from scripts.rust.bench_v053 import runner
    monkeypatch.setattr(runner, 'pidns_available', lambda: pytest.fail('缺包不應啟動 namespace'))
    res = runner.WorkerRunner(tmp_path, tmp_path, {}, tmp_path)(side, 'host', 'mgmt_main', 0, False)
    assert res.values == {}
    assert '缺少安裝包' in res.errors[0]


def test_mixed_rejects_skipped_middle_command_even_when_last_slot_ran():
    from scripts.rust.bench_v053 import verify
    cmd = lambda k: {'status': 'done', 'partial': False, 'stdout': f'm{k}\n'}
    with pytest.raises(RuntimeError, match='漏掉命令'):
        verify.mixed_commands([(0, cmd(0)), (2, cmd(2))], 30)
    verify.mixed_commands([(k, cmd(k)) for k in range(3)], 30)


@pytest.mark.parametrize('tail', [
    {'ok': False},
    {'ok': True, 'status': 'unknown'},
    {'ok': True, 'status': 'done', 'chunks': [], 'next_chunk': 0},
    {'ok': True, 'status': 'done', 'chunks': ['short'], 'next_chunk': 1, 'lost': True},
])
def test_capture_rejects_failed_unknown_empty_or_lost_output(tmp_path, monkeypatch, tail):
    ctx = scenarios.Ctx('memory_capture5', 'base', tmp_path, tmp_path, {}, {'capture_n': 1, 'capture_mb': 0.001})
    board = SimpleNamespace(sent_total=0, log=[])
    monkeypatch.setattr(ctx, 'boards', lambda *_: SimpleNamespace(idle=lambda _: True, boards=[board]))
    monkeypatch.setattr(rig, 'wait_wal_quiet', lambda *_: None)
    monkeypatch.setattr(scenarios, 'wait_command', lambda *_, **__: None)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(sock='unused'))
    class Conn:
        def __init__(self, *_):
            pass
        def close(self):
            pass
        def call(self, *_):
            return tail
    monkeypatch.setattr(rig, 'RpcConn', Conn)
    data = b'cat 1000\r\n' + (rig.ROW * 20)[:1000] + rig.PROMPT
    rows = [{'seq': 1, 'dir': 'RX', 'com': 'COM0',
             'payload_b64': __import__('base64').b64encode(data).decode()}]
    snapshots = iter([[], rows])
    monkeypatch.setattr(scenarios.verify, 'wal_rows', lambda *_: next(snapshots))
    counts = iter([0, len(data)])
    monkeypatch.setattr(scenarios.verify, 'rx_bytes', lambda *_: next(counts))
    def send(*_, **__):
        board.sent_total = len(data)
        board.log.append(('cat 1000', 0, 1))
        return {'ok': True, 'cmd_id': 'capture'}
    monkeypatch.setattr(scenarios, 'run_cmd', send)
    monkeypatch.setattr(scenarios, '_mem_values', lambda *_: pytest.fail('不完整 capture 仍產生記憶體數字'))
    with pytest.raises(RuntimeError):
        scenarios.memory_capture5(ctx)


@pytest.mark.parametrize('remaining', [None, 0, 1])
def test_bootquiet_requires_observed_quiet_window(tmp_path, monkeypatch, remaining):
    ctx = scenarios.Ctx('rx_bootquiet', 'base', tmp_path, tmp_path, {}, {'rx_seconds': 20})
    boards = SimpleNamespace(send=lambda *_: None, flood=lambda *_: None, boards=[SimpleNamespace(last_sent_mono=None)])
    monkeypatch.setattr(ctx, 'boards', lambda *_, **__: boards)
    monkeypatch.setattr(ctx, 'daemon', lambda *_: SimpleNamespace(rpc=lambda *_: {
        'ok': True, 'sessions': [{'boot_quiet_remaining_s': remaining}]}))
    monkeypatch.setattr(scenarios.time, 'sleep', lambda _: None)
    def rx(ctx, daemon, boards, start, n):
        start()
        return 1.0
    monkeypatch.setattr(scenarios, '_rx_cpu_per_mb', rx)
    with pytest.raises(RuntimeError, match='靜默窗'):
        scenarios.rx_bootquiet(ctx)


def test_isolation_rejects_path_injection_and_checks_before_writing(tmp_path):
    import tempfile
    import shutil
    root = Path(tempfile.mkdtemp(prefix='sw.verify.'))
    try:
        env = isolation.make_sandbox(root)
        for injected in (f'{root}/stubx:/usr/bin', env['PATH'] + ':/opt/live/bin', env['PATH'] + ':'):
            with pytest.raises(RuntimeError):
                isolation.assert_inside(root, {**env, 'PATH': injected})
        (tmp_path / 'systemctl').write_text('不能覆寫')
        shutil.rmtree(root / 'stub')
        (root / 'stub').symlink_to(tmp_path, target_is_directory=True)
        with pytest.raises(RuntimeError):
            isolation.make_sandbox(root)
        assert (tmp_path / 'systemctl').read_text() == '不能覆寫'
    finally:
        shutil.rmtree(root)


@pytest.mark.parametrize('vtty', ['/dev/ttyUSB0', '/dev/ttyS0', '/dev/pts/../ttyS0'])
def test_console_never_opens_physical_or_escaped_tty(vtty):
    with pytest.raises(RuntimeError, match='PTY'):
        scenarios.vtty_of({'ok': True, 'vtty': vtty})


def test_existing_sessions_in_detached_state_are_not_completed_work():
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError, match='READY'):
        verify.sessions({'ok': True, 'sessions': [{'com': 'COM0', 'state': 'DETACHED'}]}, 1)


def test_daemon_nonzero_exit_invalidates_completed_measurement(tmp_path):
    d = rig.DaemonProc(tmp_path, tmp_path, {}, 0)
    d.pid = 2_000_000_000
    d.p = SimpleNamespace(poll=lambda: 7, returncode=7)
    (tmp_path / 'daemon.err').write_text('量測後崩潰')
    with pytest.raises(RuntimeError, match='rc=7.*崩潰'):
        d.stop()


def test_mixed_requires_scheduled_flood_and_actual_bytes():
    from scripts.rust.bench_v053 import verify
    with pytest.raises(RuntimeError, match='洪流'):
        verify.mixed_floods([], 80, 1000, 1000)
    with pytest.raises(RuntimeError, match='洪流'):
        verify.mixed_floods([7], 80, 0, 1000)
    verify.mixed_floods([7], 80, 1000, 1000)
