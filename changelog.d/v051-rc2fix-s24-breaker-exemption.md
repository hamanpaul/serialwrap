---
type: fix
scope: gate
---

Slice 2.4 承接率斷路器納入擁有者豁免（OD-116，2026-12-09）：`scripts/rust/slice_breaker.py` 的豁免規則由「只認 OD-87／2026-11-14 的 2.1～2.3」改成「每個切片一組（裁決編號、裁決日期）」規則表，2.4 對應 OD-116（2026-12-09）；`tests/acceptance/breaker/slice_2.4.amendments.json` 在套用當下的最後一筆修訂原地新增 `breaker_exemption` 欄位（做法比照 d42d5558 對 2.1～2.3 的 OD-87 豁免；修訂筆數不變）。理由：比照 OD-87——0.5.0 收尾漏記窗口內快照屬流程缺漏（快照沒記，不是沒有進展）；豁免只解除 gate 阻擋，實際判定值（INSUFFICIENT）與原因仍保留於 breaker.json 與出口報告；OD-02 超限不在豁免範圍。

豁免只解除 gate 阻擋，不覆蓋實際狀態：`breaker.json` 與 `slice24.md` 仍保留實際 INSUFFICIENT、快照數／分母與判定原因，`gate_verdict` 為 `OD-87_EXEMPT`（字串值沿用，泛指擁有者豁免；實際裁決見 `exemption.decision`），`slice24_exit.sh` 的 `slice-breaker` 列因而 exit 0。OD-02 超限（Stage 2 已耗週數＋剩餘預估 > 24 週）不在豁免範圍：2.4 一旦 OD-02 超限，實際與 gate 判定皆為 FAIL、exit 1。2.1～2.3 的豁免規則（OD-87／2026-11-14）與行為不變。

新增測試（`tests/test_slice_breaker_snapshots.py`）：真實 2.4 凍結檔的「有豁免」斷言與 CLI exit 0 且保留實際值；合成夾具驗證規則表（裁決編號／日期不符即拒絕、od02 不被豁免、2.1～2.3 不接受本裁決）。

`slice24_exit.sh` 的 `slice24.md`：driver 列改顯示「豁免（裁決編號；實際狀態）」，「承接率斷路器」段加註 `OD-87_EXEMPT` 為泛指字串值、實際裁決編號與日期見「豁免」列；`docs/rust-refactor/plans/09-slice24-transfer-flash.md` 對豁免語意改為依 `slice_breaker.py` 實際行為描述（豁免解除 INSUFFICIENT 與「tripped 但 OD-02 未超限」，OD-02 超限不豁免）。
