"""批次解析 ELF 虛擬位址；不把 ELF 檔案位移誤當程式位址。"""
import collections,json,os,subprocess
from pathlib import Path
p=Path(os.environ['EVIDENCE']); allrows={}; addresses=set()
for n in (0,1,4,8):
    maps=[]
    for l in (p/f'profile-{n}-True.maps').read_text().splitlines():
        if not l.endswith('/serialwrapd'): continue
        a=l.split()[0]; maps.append(tuple(int(x,16) for x in a.split('-')))
    rows=[]
    for l in (p/f'profile-{n}-True.heap').read_text().splitlines()[1:]:
        size,*a=l.split()
        frames=[hex(x-maps[0][0]) for s in a for x in [int(s,16)] if any(lo<=x<hi for lo,hi in maps)]
        addresses.update(frames); rows.append((int(size),frames))
    allrows[n]=rows
addresses=sorted(addresses)
lines=subprocess.check_output(['addr2line','-aifCe',str(Path(os.environ['PROFILE_BIN'])/'serialwrapd'),*addresses],text=True).splitlines()
symbols={}; current=None
for line in lines:
    if line.startswith('0x'):
        current=hex(int(line,16));symbols[current]=''
    elif current is not None: symbols[current]+=line+'\n'
(p/'heap-symbols.json').write_text(json.dumps(symbols,indent=2))
result={}
for n,rows in allrows.items():
    groups=collections.Counter(); stacks=collections.Counter()
    for size,frames in rows:
        names='\n'.join(symbols[a] for a in frames)
        if 'regex_automata' in names or 'fancy_regex' in names or 'aho_corasick' in names: kind='regex'
        elif 'crossbeam_channel::channel::bounded' in names: kind='bounded_queues'
        elif 'crossbeam_channel' in names or 'sw_core::lane' in names: kind='growing_queues'
        elif 'RxShared' in names or 'RxWindow' in names: kind='rx_window'
        elif 'human_console' in names: kind='console'
        else: kind='other_live'
        groups[kind]+=size
        stacks[tuple(frames)]+=size
    result[n]=dict(groups)
    print(n,dict(groups),'total',sum(groups.values()))
    print([(size,[symbols[a] for a in frames[:7]]) for frames,size in stacks.most_common(8)])
(p/'sources-heap.json').write_text(json.dumps(result,indent=2))
