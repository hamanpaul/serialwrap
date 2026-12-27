"""量測後的成果驗證；不把成功結束碼當作完成證據。"""
from __future__ import annotations

import base64
import hashlib
import json
import re
from pathlib import Path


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
        require({s.get('device_by_id') for s in rows} == set(devices), '裝置集合不符', rows)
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
        # 假板的固定 ROW 不含空白行；命令擷取會正規化 CRLF。
        from .rig import ROW
        expected = (ROW * (n // len(ROW)) + ROW[:n % len(ROW)]).decode().replace('\r\n', '\n')
        require(expected in out.replace('\r\n', '\n'), f'cat {n} 輸出截斷或不符', {'stdout_len': len(out)})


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


def doctor(result):
    success(result, 'doctor')
    checks = result.get('checks')
    require(isinstance(checks, list) and checks, 'doctor 缺少 checks', result)
    by_name = {c.get('check'): c for c in checks}
    required = {'python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path', 'endpoint_reachable', 'version_pairing'}
    require(required <= set(by_name), 'doctor 缺少必要檢查', result)
    for c in checks:
        require(c.get('ok') is True or c.get('advisory') is True, 'doctor 必要檢查失敗', c)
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
