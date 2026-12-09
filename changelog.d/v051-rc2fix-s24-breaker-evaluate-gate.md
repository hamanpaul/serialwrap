---
type: fix
scope: gate
---

Slice 2.4 出口腳本 `scripts/rust/slice24_exit.sh` 的斷路器列改走 `slice_breaker.py evaluate-gate`（與 `p7_gate.sh` 對 2.3 相同）並寫出 `breaker.json`；`slice24.md` 新增「承接率斷路器」段，列出實際狀態、gate 判定、豁免出處與 `breaker.json` sha256／exit，driver 列在豁免時註明實際狀態、缺 `breaker.json` 時判 FAIL。

這一項只改出口腳本的呼叫方式與報告，不含豁免：沒有擁有者豁免時，窗口結束後 evaluate-gate 維持 exit 3（fail-closed），`breaker.json` 與 `slice24.md` 仍保留實際 INSUFFICIENT 與判定原因。2.4 的擁有者豁免（OD-116）由另一項變更套用，見同版「Slice 2.4 承接率斷路器納入擁有者豁免」。`docs/rust-refactor/plans/09-slice24-transfer-flash.md` 對斷路器呼叫方式的描述同步更新。

新增測試（`tests/test_slice_breaker_snapshots.py`，資源標記比照 `tests/test_slice24_cases.py`：模組層只留 `core_portable`，逐支 `memory_only`／`process_rpc`，子行程帶 `-I -X utf8`）：無豁免／有豁免兩種情境都用 tmp_path 的合成凍結檔與快照夾具驗證，對 repo 內真實 `slice_2.4` 凍結檔只驗結構，不斷言有沒有豁免。
