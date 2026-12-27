"""將本次未插樁 smaps 的 Anonymous 依映射來源互斥加總。"""
import json
import os
import re
from collections import Counter
from pathlib import Path

out = Path(os.environ['EVIDENCE'])
rows = []
for n in (0, 1, 4, 8):
    groups = Counter()
    kind = None
    for line in (out / f'profile-{n}-False.smaps').read_text().splitlines():
        match = re.match(r'^([0-9a-f]+)-([0-9a-f]+)\s+\S+\s+\S+\s+\S+\s+\d+\s*(.*)$', line)
        if match:
            lo, hi = (int(match[i], 16) for i in (1, 2))
            name = match[3]
            if name == '[heap]':
                kind = 'main_heap'
            elif name == '[stack]':
                kind = 'main_stack'
            elif name:
                kind = 'file_private'
            elif hi - lo == 2 * 1024 * 1024:
                kind = 'pthread_stack_2MiB'
            elif lo % (64 * 1024 * 1024) == 0:
                kind = 'arena'
            else:
                kind = 'other'
        elif line.startswith('Anonymous:'):
            assert kind is not None
            groups[kind] += int(line.split()[1])
    rows.append({'n': n, **groups, 'total': sum(groups.values())})
(out / 'sources-smaps.json').write_text(json.dumps(rows, indent=2))
print(json.dumps(rows, indent=2))
