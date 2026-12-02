# 協調者抽驗：design-t6-1-events.md 的判定 oracle（2026-12-02）

## 方法

1. 依設計稿 §4.2 的 `reduce_events` 寫一份參考實作（附錄 A）。
2. 依 §3 的接點規則，手工把情境寫成事件序列。
3. 每個情境比對三方：
   - oracle 的結果；
   - 設計稿自己寫的預期值（§8.3～8.5、§9.3）；
   - 現行程式 `8f9997b5` 的實測，或既有測試的斷言。
4. 每個情境另對事件的所有排列重算一次，確認結果與遍歷順序無關（§4.3）。

## 結果

### 28 個代表情境

- **與現行程式不同的只有 3 格**，正好是設計稿明列要改的：
  - R8-01 的兩個反例；
  - §9.1 的 A1（`test_b_rc1_without_product_evidence_is_infra[True]`，`RELEASE_UNCONFIRMED` 改為 `SUITE_INFRA_ERROR`）。
- 其餘 15 格的既有行為，oracle 全部重現。這 15 格是設計稿 §9.3 要「補精確 reason」的既有測試，抽驗前我逐支實跑取得現行值。
- **設計稿自相矛盾 1 處**：
  - 位置：§8.4 第 2 項「collect K→G→cleanup V 最終 RELEASE_UNCONFIRMED」。
  - 依 §4.2 的 reducer，重試時 G 的序號早於 cleanup V，結果應為 `INFRA_ERROR/HARNESS_COMPARATOR_ERROR`。
  - 這也符合設計稿 §9.3 第 63 列「兩個順序皆有 G → COMPARATOR_ERROR」，以及現行 `interrupt-then-exception-collect-side-findings` 的實測。
  - **更正**：該格預期改為 `INFRA_ERROR/HARNESS_COMPARATOR_ERROR`，重拋的仍是 K。
- 遍歷順序：28 格全部與排列無關。

### 198 格單一事件（協調者工作檔 invariants-events.md 的 3.2a 表）

- 依設計稿 §3 的規則逐區手推，198 格與 fix7 探針的實測值全部一致。設計稿沒有改變任何單一事件的值。
- 理由：
  - suite 入口注入（替身在進入真正的 run_side 前就拋出，沒有 endpoints）時，依 §3.6 第 1 列判 RELEASE_UNCONFIRMED；
  - 命令中途注入時，依第 2 列判 ABORTED。
  兩者分別對應矩陣的入口格與 R7-03 的中途格，與實測相符。

## 結論

oracle 可採用。§8.4 第 2 項要照上面的更正修改；其他抽驗的情境都與規則、既有行為一致。

## 附錄 A：抽驗用參考 reducer 與情境

只供抽驗，不是產品或測試程式；正式的 oracle 由實作者依設計稿 §8.1 另寫在測試側。

```python
"""依 design-t6-events.md §4.2 寫的參考判定（協調者抽驗用，不提交）。"""
from itertools import permutations
RANK = {v: i for i, v in enumerate(("FAIL","BASELINE_INVALID","INFRA_ERROR","ABORTED","PASS"))}
def E(seq, verdict, reason, rnd=None, use="run_only"):
    return dict(seq=seq, v=verdict, r=reason, round=rnd, use=use)
def reduce_events(events):
    c = [e for e in events if e["v"] is not None]
    w = min(c, key=lambda e: (RANK[e["v"]], e["seq"]))
    if w["v"] != "FAIL":
        return (w["v"], w["r"])
    r = w["round"]; assert r is not None
    def first(use, **kw):
        xs = [e for e in events if e["round"] == r and e["use"] == use and all(e[k]==v for k,v in kw.items())]
        return min(xs, key=lambda e: e["seq"]) if xs else None
    a = first("round_abort")
    if a: return ("FAIL", a["r"])
    if first("round_comparator"): return ("FAIL", "COMPARATOR_ERROR")
    cb = first("round_combine", v="FAIL")
    if cb: return ("FAIL", cb["r"])
    return ("FAIL", None)
K = lambda s, rnd=None, use="round_abort": E(s, "ABORTED", "ABORTED", rnd, use)
S = lambda s, rnd=None, use="round_abort": E(s, "INFRA_ERROR", "SUITE_INFRA_ERROR", rnd, use)
I = lambda s, reason, rnd=None, use="round_abort": E(s, "INFRA_ERROR", reason, rnd, use)
FAILF = lambda s, rnd: E(s, "FAIL", None, rnd, "finding")
COMB = lambda s, v, rnd, reason=None: E(s, v, reason, rnd, "round_combine")
# 情境：(名稱, 事件, sol 稿中寫的預期, 現行程式實測或既有斷言)
cases = [
 ("R8-01(1) boot G→frozen V", [I(1,"RELEASE_UNCONFIRMED",use="run_only"), I(2,"CASE_SET_INCOMPLETE",use="run_only")], ("INFRA_ERROR","RELEASE_UNCONFIRMED"), ("INFRA_ERROR","CASE_SET_INCOMPLETE")),
 ("R8-01(2) A collect G(恢復)→release V", [I(1,"COMPARATOR_ERROR",1,"run_only"), I(2,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","COMPARATOR_ERROR"), ("INFRA_ERROR","RELEASE_UNCONFIRMED")),
 ("A1 rc1 suite INFRA→release unknown", [I(1,"SUITE_INFRA_ERROR",1), I(2,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","SUITE_INFRA_ERROR"), ("INFRA_ERROR","RELEASE_UNCONFIRMED")),
 ("#61 unverified-a：identity V→collect K", [I(1,"ARTIFACT_MISMATCH",1), K(2,1)], ("INFRA_ERROR","ARTIFACT_MISMATCH"), ("INFRA_ERROR","ARTIFACT_MISMATCH")),
 ("#61 verified-a：collect G→K", [I(1,"COMPARATOR_ERROR",1,"run_only"), K(2,1)], ("INFRA_ERROR","COMPARATOR_ERROR"), ("INFRA_ERROR","COMPARATOR_ERROR")),
 ("#62 identity V→collect S", [I(1,"ARTIFACT_MISMATCH",1), S(2,1)], ("INFRA_ERROR","ARTIFACT_MISMATCH"), ("INFRA_ERROR","ARTIFACT_MISMATCH")),
 ("#63 collect K→G", [K(1,1), I(2,"COMPARATOR_ERROR",1,"run_only")], ("INFRA_ERROR","COMPARATOR_ERROR"), ("INFRA_ERROR","COMPARATOR_ERROR")),
 ("#60 A suite 入口 K（無 endpoints）", [K(1,1), I(2,"RELEASE_UNCONFIRMED",1), I(3,"SUITE_INFRA_ERROR",None,"run_only")], ("INFRA_ERROR","RELEASE_UNCONFIRMED"), ("INFRA_ERROR","RELEASE_UNCONFIRMED")),
 ("#60 before-B K", [COMB(0,"PASS",None) if False else K(1,1)], ("ABORTED","ABORTED"), ("ABORTED","ABORTED")),
 ("#60 r1 FAIL→r2-B 入口 K", [FAILF(1,1), COMB(2,"FAIL",1), K(3,2), I(4,"RELEASE_UNCONFIRMED",2)], ("FAIL",None), ("FAIL",None)),
 ("#60 r1 FAIL→r2-B 入口 S", [FAILF(1,1), COMB(2,"FAIL",1), S(3,2), I(4,"RELEASE_UNCONFIRMED",2)], ("FAIL",None), ("FAIL",None)),
 ("#69 A1 命令中途 K（有 endpoints）", [K(1,1)], ("ABORTED","ABORTED"), ("ABORTED","ABORTED")),
 ("#69 A1 命令中途 S", [S(1,1)], ("INFRA_ERROR","SUITE_INFRA_ERROR"), ("INFRA_ERROR","SUITE_INFRA_ERROR")),
 ("#69 r1 FAIL→r2-B 中途 K", [FAILF(1,1), COMB(2,"FAIL",1), K(3,2)], ("FAIL",None), ("FAIL",None)),
 ("#11 r1 FAIL→r2 比較 G", [FAILF(1,1), COMB(2,"FAIL",1), I(3,"COMPARATOR_ERROR",2,"round_comparator")], ("FAIL",None), ("FAIL",None)),
 ("#35 identity K（FAIL 未驗證）", [K(1,1)], ("ABORTED","ABORTED"), ("ABORTED","ABORTED")),
 ("#05 B FAIL→release unknown", [FAILF(1,1), I(2,"RELEASE_UNCONFIRMED",1)], ("FAIL","RELEASE_UNCONFIRMED"), ("FAIL","RELEASE_UNCONFIRMED")),
 ("#68 suite 後 K→cleanup K'", [K(1,1), K(2,1), I(3,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","RELEASE_UNCONFIRMED"), ("INFRA_ERROR","RELEASE_UNCONFIRMED")),
 ("§8.4(1) boot G→frozen V→inventory G", [I(1,"RELEASE_UNCONFIRMED",use="run_only"), I(2,"CASE_SET_INCOMPLETE",use="run_only"), I(3,"SUITE_INFRA_ERROR",use="run_only")], ("INFRA_ERROR","RELEASE_UNCONFIRMED"), None),
 ("§8.4(2) collect G1→G2→cleanup V", [I(1,"COMPARATOR_ERROR",1,"run_only"), I(2,"COMPARATOR_ERROR",1,"run_only"), I(3,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","COMPARATOR_ERROR"), None),
 ("§8.4(2) collect K→G→cleanup V", [K(1,1), I(2,"COMPARATOR_ERROR",1,"run_only"), I(3,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","RELEASE_UNCONFIRMED"), None),
 ("§8.4(2) collect G→S→cleanup V", [I(1,"COMPARATOR_ERROR",1,"run_only"), S(2,1), I(3,"RELEASE_UNCONFIRMED",1)], ("INFRA_ERROR","COMPARATOR_ERROR"), None),
 ("§8.4(3) FAIL→K→release V", [FAILF(1,1), K(2,1), I(3,"RELEASE_UNCONFIRMED",1)], ("FAIL","ABORTED"), None),
 ("§8.4(3) suite INFRA→FAIL→K", [I(1,"SUITE_INFRA_ERROR",1), FAILF(2,1), K(3,1)], ("FAIL","SUITE_INFRA_ERROR"), None),
 ("§8.4(4) K→inventory G→report S", [K(1,1), I(2,"SUITE_INFRA_ERROR",None,"run_only"), S(3,None,"run_only")], ("INFRA_ERROR","SUITE_INFRA_ERROR"), None),
 ("§8.4(5) r1 FAIL→r2-B K→r2 cleanup V", [FAILF(1,1), COMB(2,"FAIL",1), K(3,2), I(4,"RELEASE_UNCONFIRMED",2)], ("FAIL",None), None),
 ("§8.5 r1 PASS→r2-B FAIL→r2-A abort", [COMB(1,"PASS",1), FAILF(2,2), I(3,"RELEASE_UNCONFIRMED",2)], ("FAIL","RELEASE_UNCONFIRMED"), None),
 ("§8.5 r1 BASELINE_INVALID→r2 INFRA", [COMB(1,"BASELINE_INVALID",1,"BASELINE_INVALID"), I(2,"SUITE_INFRA_ERROR",2)], ("BASELINE_INVALID","BASELINE_INVALID"), None),
]
bad = 0
print(f"{'情境':40s} | oracle | sol 稿 | 現行")
for name, ev, sol, cur in cases:
    o = reduce_events(ev)
    # 遍歷順序無關（同 seq）
    for p in permutations(ev):
        assert reduce_events(list(p)) == o
    flag = []
    if o != sol: flag.append("≠sol稿"); bad += 1
    if cur is not None and o != cur: flag.append("≠現行")
    print(f"{name:40s} | {o} | {sol} | {cur} {' '.join(flag)}")
print("oracle 與 sol 稿不一致：", bad)
```
