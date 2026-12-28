"""量測後的成果驗證；不把成功結束碼當作完成證據。"""
from __future__ import annotations

import base64
import hashlib
import json
import re
from pathlib import Path


# 依固定列與每 65,536 bytes 重起列的既定負載獨立核對，含命令回顯與字面 prompt。
# 不在執行時呼叫送端產生器推導摘要，避免送端與驗證器一起接受錯誤內容。
CAT_TRANSFER_SHA256 = {
    1_000_000: 'b70181bdaab52f7947856c2b12d4f4e9210f864b7ba65cc7fa475eb6ea899b6b',
    2_000_000: '345a2d0371201bef97a58f539cdec088547458e3fd526538b5d7a8599039bc1b',
    4_000_000: '7238dd4a07c72bc284556c344a313521dbae3174bd5d9bc9f96d03a24d28463e',
    10_000_000: 'b5041a1d5b6b1e7a564f7f7a463db1720c9ec4d34719aced6cda25953091d499',
}


def require(condition, what, result=None):
    if not condition:
        raise RuntimeError(f'{what}：{str(result)[:900]}')


def success(result, what):
    require(isinstance(result, dict) and result.get('ok') is True, f'{what} 未成功', result)
    return result


def sessions(result, n, devices=None):
    success(result, 'session.list')
    rows = result.get('sessions')
    require(isinstance(rows, list) and len(rows) == n, 'session 數量不符', result)
    require(all(s.get('state') == 'READY' for s in rows), 'session 未全部 READY', rows)
    require({s.get('com') for s in rows} == {f'COM{i}' for i in range(n)}, 'COM 集合不符', rows)
    if devices is not None:
        require({(s.get('com'), s.get('device_by_id')) for s in rows}
                == {(f'COM{i}', device) for i, device in enumerate(devices)}, 'COM 與裝置配對不符', rows)
    return rows


def health(result, pid, n):
    success(result, 'health.status')
    require(result.get('pid') == pid and result.get('running') is True and result.get('sessions') == n,
            'daemon 身分或 session 數量不符', result)


def ping(result):
    success(result, 'health.ping')
    require(result.get('pong') is True, 'ping 缺少 pong', result)


def command(result, cmdline):
    require(result.get('status') == 'done' and not result.get('error_code') and result.get('partial') is False,
            '命令未完整完成', result)
    out = result.get('stdout')
    require(isinstance(out, str), '命令缺少 stdout', result)
    if cmdline.startswith('echo '):
        require(cmdline[5:].replace('"', '') in out.splitlines(), 'echo 輸出內容不符', result)
    elif cmdline.startswith('cat '):
        n = int(cmdline.split()[1])
        expected = cat_payload(n).decode().replace('\r\n', '\n')
        require(expected in out.replace('\r\n', '\n'), f'cat {n} 輸出截斷或不符', {'stdout_len': len(out)})


def cat_payload(n):
    """直接重用假板填充規則，避免驗證器自行計算另一份負載。"""
    from .rig import Boards
    from types import SimpleNamespace
    boards = object.__new__(Boards)
    board = SimpleNamespace(out=bytearray(), flood_left=n, tail=b'')
    chunks = []
    while board.flood_left:
        boards._refill(board)
        chunks.append(bytes(board.out))
        board.out.clear()
    return b''.join(chunks)


def cat_transfer(rows, n):
    """以獨立固定摘要核對完整回顯、分塊負載與 prompt。"""
    require(n in CAT_TRANSFER_SHA256, 'cat 負載缺少已核對的固定摘要', n)
    actual = b''.join(base64.b64decode(r['payload_b64']) for r in rows
                      if r.get('dir') == 'RX' and r.get('com') == 'COM0')
    digest = hashlib.sha256(actual).hexdigest()
    require(digest == CAT_TRANSFER_SHA256[n], 'cat 全量 WAL 內容不符',
            {'expected_sha256': CAT_TRANSFER_SHA256[n], 'actual_sha256': digest, 'actual_bytes': len(actual)})
    return actual


def big_output(result, rows, n):
    """全量另由 WAL 證明；stdout 依 Python 的 RX 視窗與擷取規則核對。"""
    from sw_core.session_manager import SessionManager
    from sw_core.uart_io import UARTBridge
    from types import SimpleNamespace
    from .rig import PROMPT
    data = cat_transfer(rows, n)
    bridge = UARTBridge('COM0', 'unused', SimpleNamespace(), None)
    bridge._append_rx_text(data)  # 僅記憶體操作，不啟動 bridge 或開埠。
    manager = object.__new__(SessionManager)
    # BC-22：已知字面 prompt 可裁掉同行 suffix；必要 post-TX RX 遺失須標 partial。
    expected = manager._extract_command_stdout(bridge.rx_text_from(0), f'cat {n}', re.escape(PROMPT.decode()) + r'$')
    partial = bridge._rx_trimmed > 0
    require(result.get('status') == 'done' and not result.get('error_code') and result.get('partial') is partial,
            '大輸出命令未完整完成', result)
    require(result.get('stdout') == expected, '大輸出 stdout 視窗尾段不符',
            {'expected_len': len(expected), 'actual_len': len(result.get('stdout') or '')})


def mixed_commands(commands, duration):
    expected = list(range(int((duration - 0.000001) // 10) + 1))
    require([k for k, _ in commands] == expected, '混合負載漏掉命令排程', [k for k, _ in commands])
    for k, result in commands:
        command(result, f'echo m{k}')


def mixed_floods(indices, duration, sent, burst):
    expected = [k for k in range(int((duration - 0.000001) // 10) + 1) if k % 30 == 7]
    require(indices == expected, '混合負載洪流次數不符', indices)
    require(sent >= len(expected) * burst, '混合負載洪流實送量不足', sent)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tree_sha(root, prefix=''):
    material = []
    for p in sorted(root.rglob('*'), key=lambda p: p.relative_to(root).as_posix().encode()):
        if p.is_file() and '__pycache__' not in p.parts and p.suffix != '.pyc':
            material.append(prefix + p.relative_to(root).as_posix() + '\0' + sha(p) + '\n')
    return hashlib.sha256(''.join(material).encode()).hexdigest()


def bundle(path, bin_dir=None):
    """接受完整版本目錄或含 versions 的發行根目錄，拒絕缺清單與混用 binary。"""
    root = Path(path)
    if not (root / 'release-manifest.json').is_file():
        root = (root / 'bin/serialwrap').resolve().parent.parent
    require((root / 'release-manifest.json').is_file(), '缺少安裝包清單', str(path))
    for p in root.rglob('*'):
        require(p.resolve().is_relative_to(root.resolve()), '安裝包 symlink 越界', str(p))
    m = json.loads((root / 'release-manifest.json').read_text())
    require(re.fullmatch(r'\d+\.\d+\.\d+(?:[-+][\w.-]+)?', m.get('bundle_version', '')),
            '安裝包版本格式不符', m.get('bundle_version'))
    sums = root / 'SHA256SUMS'
    require(sums.is_file(), '缺少安裝包 SHA256SUMS', str(root))
    listed = set()
    for line in sums.read_text().splitlines():
        digest, rel = line.split(maxsplit=1)
        rel = rel.lstrip('*')
        require(not Path(rel).is_absolute() and '..' not in Path(rel).parts, '清單路徑越界', rel)
        f = root / rel
        require(f.is_file() and sha(f) == digest, '安裝包檔案摘要不符', rel)
        listed.add(rel)
    comp = m['components']
    refs = [comp['cli'], comp['daemon']['launcher'], comp['daemon']['runtime']]
    for item in refs:
        rel = item['path']
        require(rel in listed and sha(root / rel) == item['sha256'], 'manifest 元件不符', item)
    require((root / 'py/sw_core').is_dir() and (root / 'py/sw_core/assets/profiles').is_dir(), '安裝包缺少 runtime／資產')
    assets = comp['assets']
    for rel, expected in (
        ('py/sw_core/assets/skill/SKILL.md', assets['skill_sha256']),
        ('py/sw_core/assets/skill/SKILL_WINDOWS.md', assets['skill_windows_sha256']),
    ):
        require(rel in listed and sha(root / rel) == expected, 'manifest 資產摘要不符', rel)
    package = tree_sha(root / 'py/sw_core', 'sw_core/')
    require(package == comp['daemon']['package']['tree_sha256']
            == comp['python_cli_delegate']['tree_sha256'], 'manifest Python 樹摘要不符')
    require(tree_sha(root / 'py/sw_core/assets/profiles') == assets['profiles_sha256'], 'manifest profiles 摘要不符')
    if bin_dir is not None:
        for name in ('serialwrap', 'serialwrapd'):
            require(sha(root / 'bin' / name) == sha(Path(bin_dir) / name), '安裝包與受測執行檔不符', name)
    return root, m


def installed(root, source):
    source, m = bundle(source)
    version = root / 'versions' / m['bundle_version']
    require(version.is_dir(), '安裝沒有產生版本目錄', str(version))
    actual, im = bundle(version)
    require(im == m and actual == version, '安裝後清單不同')
    for name in ('serialwrap', 'serialwrapd'):
        entry = root / 'bin' / name
        require(entry.is_file() and entry.resolve() == (version / 'bin' / name).resolve(), '安裝入口指向錯誤版本', str(entry))
    current = json.loads((root / 'current-release.json').read_text())
    require(current.get('bundle_version') == m['bundle_version']
            and current.get('dir') == f"versions/{m['bundle_version']}", 'current-release 版本或路徑不符', current)


def install(result, root, source, op):
    success(result, 'setup')
    r = success(result.get(op), op)
    require(r.get('op') == op and not any(r.get(k) for k in ('revert_pending', 'reverted', 'revert_error', 'reason')),
            '安裝未收斂', r)
    steps = r.get('steps', [])
    require({'verify', 'backup_and_switch', 'start_and_verify'} <= {s.get('step') for s in steps}
            and all(s.get('ok') is True for s in steps), '安裝步驟不完整', r)
    require(not result.get('pending_sudo') and not r.get('detail', {}).get('pending_sudo'), '安裝仍需 sudo', r)
    installed(root, source)
    m = json.loads((Path(source) / 'release-manifest.json').read_text())
    require(r.get('to_version') == m['bundle_version'], '安裝報告版本不符', r)


def setup(result, root, source):
    success(result, '已安裝入口 setup')
    s = result.get('setup', {})
    require(s.get('applied') is True and s.get('mode') == 'on-demand' and s.get('pending_sudo') == []
            and not result.get('pending_sudo'), 'setup 未完成', result)
    installed(root, source)


def doctor(result, in_namespace=False):
    """`in_namespace`：隔離的 user namespace 對應不到主機群組，`dialout` 必然不過；只容許這一項，其他照舊。"""
    checks = result.get('checks')
    require(isinstance(checks, list) and checks, 'doctor 缺少 checks', result)
    by_name = {c.get('check'): c for c in checks}
    # Linux 完整安裝入口的固定檢查集合；advisory 不能由回應自行放寬。
    advisory = {'other_serialwrap_installs', 'serialwrap_minicom_on_path', 'jq_on_path',
                'minicom_on_path', 'systemd', 'daemon_code_current', 'wal_dir',
                'profile_bootloader_prompts', 'profile_template_fields', 'devices', 'wsl_systemd'}
    required = advisory | {'python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path',
                           'dialout', 'supervision_mode', 'single_daemon', 'endpoint_reachable',
                           'wal_writable', 'version_pairing'}
    require(len(by_name) == len(checks), 'doctor 檢查重複', result)
    require(required <= set(by_name), 'doctor 缺少必要檢查', result)
    failed = [c for c in checks
              if c.get('ok') is not True and not (c.get('check') in advisory and c.get('advisory') is True)]
    for c in failed:
        require(in_namespace and c.get('check') == 'dialout', 'doctor 必要檢查失敗', c)
    require(result.get('ok') is (not failed), 'doctor 總結與各項檢查不符', result)
    for name in ('python', 'pyyaml'):
        c = by_name[name]
        require(c.get('ok') is True and re.fullmatch(r'\d+\.\d+(?:\.\d+)?', c.get('detail', '')),
                'doctor 未執行 runtime 版本檢查', c)


def wal_rows(root):
    """只讀當前沙箱 WAL（含輪替檔），檢查 payload 自洽後交給成果 oracle。"""
    rows = []
    for f in sorted((root / 'wal').glob('raw.wal.ndjson*')):
        for line in f.read_bytes().splitlines():
            r = json.loads(line)
            p = base64.b64decode(r['payload_b64'], validate=True)
            require(r.get('len') == len(p), 'WAL payload 長度不符', r)
            import zlib
            require(r.get('crc32') == '%08x' % zlib.crc32(p), 'WAL CRC 不符', r)
            rows.append(r)
    return sorted(rows, key=lambda r: r['seq'])


def rx_bytes(root):
    return sum(r['len'] for r in wal_rows(root) if r.get('dir') == 'RX')


def received(root, before, expected):
    got = rx_bytes(root) - before
    require(got == expected, f'RX／WAL 實收量不符，預期 {expected}，實收 {got}')


def wal_result(result, method, params, rows):
    success(result, method)
    selected = [r for r in rows if (not params.get('selector') or r.get('com') == params['selector'])]
    limit = params['limit']
    if method == 'wal.range':
        # wal.range 依 Python 基線忽略 selector，from_seq 為 exclusive。
        selected = [r for r in rows if r['seq'] > params.get('from_seq', 0)][:limit]
        if params.get('to_seq', 0) > 0:
            selected = [r for r in selected if r['seq'] <= params['to_seq']]
        got = result.get('records')
        keys = ('seq', 'com', 'payload_b64', 'len', 'crc32')
        require(isinstance(got, list) and [{k: r.get(k) for k in keys} for r in got]
                == [{k: r.get(k) for k in keys} for r in selected], 'WAL 查詢筆數／內容不符', result)
    else:
        selected = selected[-limit:]
        # 純 Python 基線函式，沒有 I/O；避免另寫一份文字正規化規則。
        from sw_core.wal import rows_to_text_lines
        expected = rows_to_text_lines(selected)
        require(result.get('lines') == expected and result.get('returned') == len(expected),
                'log.tail_text 筆數／內容不符', result)


def wal_tail_params(result, rows):
    """以穩定磁碟快照決定尾端，另驗 daemon 自報序號。"""
    success(result, 'wal.current_seq')
    require(len(rows) >= 20, 'WAL 尾端不足 20 筆')
    last = rows[-1]['seq']
    require(result.get('seq') == last, 'wal.current_seq 與磁碟快照不符', result)
    require([r['seq'] for r in rows[-20:]] == list(range(last - 19, last + 1)), 'WAL 尾端序號不連續')
    return {'from_seq': last - 20, 'to_seq': last, 'limit': 1000}


def capture(pages, rows, cmd_id, *, before_seq=None):
    """按 Python 基線的 chunk 上限重播 WAL，精確核對尾段、游標與正常淘汰。"""
    from sw_core.constants import BG_CAPTURE_MAX_BYTES
    from sw_core.session_manager import BackgroundCapture, clean_text
    require(bool(pages), 'capture 缺少頁面')
    first = pages[0]
    start, end = first.get('from_seq'), first.get('last_seq')
    require(isinstance(start, int) and isinstance(end, int) and end >= start, 'capture 缺少序號範圍', first)
    rx = [r for r in rows if r.get('dir') == 'RX' and r.get('com') == 'COM0']
    require(bool(rx), 'capture 沒有對應 WAL RX')
    watermark = rows[0]['seq'] - 1 if before_seq is None else before_seq
    tx = [r for r in rows if r.get('dir') == 'TX' and r.get('com') == 'COM0' and r.get('cmd_id') == cmd_id]
    if before_seq is not None:
        require(bool(tx), 'capture 缺少本次命令 TX 界線', cmd_id)
    boundary = tx[0]['seq'] if tx else rx[0]['seq']
    # UART 寫入早於 TX WAL；reader 可先把 RX 落筆，兩個上界須各自成立。
    require(watermark < start <= boundary and start <= rx[0]['seq'], 'capture 起點超出本次命令範圍', first)
    expected = BackgroundCapture(cmd_id, 'COM0', start, 1.0, '', status='done')
    for row in rx:
        chunk = clean_text(base64.b64decode(row['payload_b64']).decode('utf-8', 'replace'))
        if chunk:
            expected.add_chunk(chunk, BG_CAPTURE_MAX_BYTES)
            expected.last_seq = row['seq']
    retained, dropped = list(expected.chunks), expected.dropped_chunks
    require(bool(retained), 'capture 沒有對應 WAL RX')
    require(end == expected.last_seq, 'capture 終點不等於最後納入的 RX 序號', first)
    cursor, actual = 0, []
    for page in pages:
        success(page, 'command.result_tail')
        require(page.get('cmd_id') == cmd_id and page.get('status') == 'done'
                and not page.get('error_code'), 'capture 終態或命令不符', page)
        require(page.get('from_seq') == start and page.get('last_seq') == end
                and page.get('dropped_chunks') == dropped, 'capture 範圍或淘汰紀錄不符', page)
        part = page.get('chunks')
        require(isinstance(part, list) and all(isinstance(c, str) for c in part), 'capture 缺少 chunks', page)
        require(page.get('from_chunk') == cursor and page.get('lost') is (cursor < dropped)
                and page.get('next_chunk') == max(cursor, dropped) + len(part), 'capture 游標或 lost 不符', page)
        actual.extend(part)
        cursor = page['next_chunk']
    require(actual == retained and cursor == dropped + len(retained), 'capture 保留尾段不符')


def console_pty(pid, path):
    """開埠前證明私有 devpts 與該 daemon 持有的 master；外部／過期 PTY 一律拒絕。"""
    import os
    host_dev = os.environ.get('SW_BENCH_HOST_DEVPTS')
    require(host_dev is not None and str(os.stat('/dev/pts').st_dev) != host_dev,
            'console 缺少私有 devpts 隔離')
    require(isinstance(pid, int) and pid > 0, 'console 缺少 daemon 身分')
    try:
        require(os.readlink(f'/proc/{pid}/ns/mnt') == os.readlink('/proc/self/ns/mnt'),
                'console daemon 不在本 worker mount namespace')
        dev = os.stat('/dev/pts').st_dev
        mount_ids = {line.split()[0] for line in Path(f'/proc/{pid}/mountinfo').read_text().splitlines()
                     if line.split()[2] == f'{os.major(dev)}:{os.minor(dev)}' and ' - devpts ' in line}
        index = str(int(Path(path).name))
        for fd in Path(f'/proc/{pid}/fdinfo').iterdir():
            try:
                fields = dict(line.split(':', 1) for line in fd.read_text().splitlines() if ':' in line)
            except FileNotFoundError:
                continue  # 列舉期間已關閉的 fd 不是所有權證據。
            if fields.get('tty-index', '').strip() == index and fields.get('mnt_id', '').strip() in mount_ids:
                return
    except (OSError, ValueError) as e:
        raise RuntimeError(f'console 無法證明 PTY 歸屬：{e}') from e
    raise RuntimeError('console PTY 並非本次 daemon 持有')
